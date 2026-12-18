// Stage 98: one session lease across rig.ts calls, same-owner re-entry, a preferred slot that falls back, and the
// rig CLI helpers that scope game commands to the slot's own ARK.
import { describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  acquireRigLease,
  acquireRigLeaseOrWait,
  describeHolders,
  LeaseHeldError,
  leaseStatus,
  readLease,
  releaseSlot,
  slotPaths,
  spawnSessionHolder,
  isPidAlive,
  verifyStageLease,
  leaseEnvToken,
} from "./lease.ts";
import { formatAb, launchArgsOf, parseOpts, scopeToSlot, werFaultPids } from "./rig.ts";
import { testmapJoinOf, GAME_HOST } from "./identity.ts";
import { assertRigStageAllowed } from "../dev.ts";

const DEAD = 999_777;
function rigHome() {
  const home = mkdtempSync(join(tmpdir(), "rig-session-"));
  return { home, done: () => rmSync(home, { recursive: true, force: true }) };
}
const quiet = { log: () => {}, branch: "t3/s" };

describe("session lease: held by its owner across processes, not by a pid", () => {
  test("a session written by a process that exited stays active; another owner is refused; the owner re-enters", () => {
    const { home, done } = rigHome();
    try {
      const alive = (p: number) => p !== DEAD;
      const s = acquireRigLease("proof", 600, { home, pid: DEAD, session: true, isPidAlive: alive, ...quiet });
      expect(s.slot).toBe("rig-1");
      expect(readLease("rig-1", home)?.session).toBe(true);
      // The acquiring CLI is gone (pid dead), the lease is not.
      expect(leaseStatus(readLease("rig-1", home), Date.now(), alive)).toBe("active");
      // Another owner pinned to rig-1 is refused with the holder named.
      expect(() => acquireRigLease("other", 600, { home, slot: "rig-1", only: true, pid: 4242, isPidAlive: alive, ...quiet })).toThrow(/rig-1: held by proof/);
      // The same owner from a new process re-enters the same lease (same since), renewing the expiry.
      const again = acquireRigLease("proof", 1200, { home, pid: 4343, isPidAlive: alive, ...quiet });
      expect(again.slot).toBe("rig-1");
      expect(again.record.since).toBe(s.record.since);
      expect(Date.parse(again.record.expires)).toBeGreaterThan(Date.parse(s.record.expires));
      // The first handle stays valid (renewal, not takeover) and sees the new expiry.
      expect(() => s.assertValid()).not.toThrow();
      expect(s.remainingS()).toBeGreaterThan(900);
      // A stage authorized by the session's env token passes although its pid is dead.
      expect(verifyStageLease("rig-1", leaseEnvToken(again), home, Date.now(), alive, 1)).toBeTruthy();
      // releaseSlot ends it for its owner only.
      expect(() => releaseSlot("rig-1", "other", home, alive)).toThrow(LeaseHeldError);
      expect(releaseSlot("rig-1", "proof", home, alive)).toBe("released");
      expect(readLease("rig-1", home)).toBeNull();
    } finally {
      done();
    }
  });

  test("re-entry finds the owner's lease on whichever slot it holds", () => {
    const { home, done } = rigHome();
    try {
      acquireRigLease("first", 600, { home, slot: "rig-1", only: true, pid: process.pid, ...quiet });
      const mine = acquireRigLease("me", 600, { home, pid: DEAD, session: true, isPidAlive: (p) => p !== DEAD, ...quiet });
      expect(mine.slot).toBe("rig-2");
      // No slot named: the owner's rig-2 comes back, not a fresh rig-1 attempt.
      const back = acquireRigLease("me", 600, { home, pid: 1, isPidAlive: (p) => p !== DEAD && p !== 1, ...quiet });
      expect(back.slot).toBe("rig-2");
      expect(back.record.since).toBe(mine.record.since);
    } finally {
      done();
    }
  });

  test("a lease renewed by its owner is not expired by an older handle's timer", async () => {
    const { home, done } = rigHome();
    try {
      const expired: string[] = [];
      const short = acquireRigLease("renew", 0.3, { home, pid: process.pid, onExpire: () => expired.push("x"), ...quiet });
      acquireRigLease("renew", 60, { home, pid: process.pid, ...quiet });
      await Bun.sleep(600);
      expect(expired).toEqual([]);
      expect(readLease("rig-1", home)?.owner).toBe("renew");
      expect(() => short.assertValid()).not.toThrow();
    } finally {
      done();
    }
  });
});

describe("preferred slot falls back to the free one unless --only", () => {
  test("--slot rig-1 held: takes rig-2 when there is room; --only refuses; rig-2 without room falls back to rig-1", () => {
    const { home, done } = rigHome();
    try {
      acquireRigLease("holder", 600, { home, slot: "rig-1", only: true, pid: process.pid, ...quiet });
      const fb = acquireRigLease("w", 600, { home, slot: "rig-1", pid: process.pid, freeRamGiB: () => 32, freeVramMiB: () => 6000, slotRunning: () => true, ...quiet });
      expect(fb.slot).toBe("rig-2");
      fb.release();
      expect(() => acquireRigLease("w2", 600, { home, slot: "rig-1", only: true, pid: process.pid, ...quiet })).toThrow(/rig-1: held by holder/);
    } finally {
      done();
    }
    const two = rigHome();
    try {
      // rig-1 free, rig-2 preferred but blocked by VRAM next to a leased rig-1? rig-1 is free here, so prefer->fallback order.
      acquireRigLease("other", 600, { home: two.home, slot: "rig-2", only: true, pid: process.pid, ...quiet });
      const fb = acquireRigLease("w", 600, { home: two.home, slot: "rig-2", pid: process.pid, ...quiet });
      expect(fb.slot).toBe("rig-1");
      // rig-2 --only while held: refused with the holder.
      expect(() => acquireRigLease("w3", 600, { home: two.home, slot: "rig-2", only: true, pid: process.pid, ...quiet })).toThrow(/rig-2: held by other/);
    } finally {
      two.done();
    }
  });

  test("session any takes the first free slot with room: rig-2, then rig-3", () => {
    const { home, done } = rigHome();
    try {
      acquireRigLease("holder", 600, { home, slot: "rig-1", only: true, pid: process.pid, ...quiet });
      const roomy = { freeRamGiB: () => 32, freeVramMiB: () => 9000, slotRunning: () => true, ...quiet };
      const second = acquireRigLease("second", 600, { home, pid: process.pid, ...roomy });
      expect(second.slot).toBe("rig-2");
      const third = acquireRigLease("third", 600, { home, pid: process.pid, ...roomy });
      expect(third.slot).toBe("rig-3");
      second.release();
      third.release();
    } finally {
      done();
    }
  });

  test("a waiter on a preferred slot takes the other slot as soon as it frees", async () => {
    const { home, done } = rigHome();
    const h1 = Bun.spawn([process.execPath, "-e", "setInterval(() => {}, 10000)"], { stdin: "ignore", stdout: "ignore", stderr: "ignore" });
    try {
      acquireRigLease("a", 600, { home, slot: "rig-1", only: true, pid: h1.pid, ...quiet });
      const b = acquireRigLease("b", 600, { home, slot: "rig-2", only: true, pid: process.pid, ...quiet });
      acquireRigLease("c3", 600, { home, slot: "rig-3", only: true, pid: process.pid, ...quiet });
      const logs: string[] = [];
      const waiting = acquireRigLeaseOrWait("c", 600, { home, slot: "rig-1", wait: true, waitTimeoutS: 15, log: (m) => logs.push(m), branch: "t3/c", freeRamGiB: () => 32 });
      expect(logs[0]).toMatch(/^waiting for rig slot: all rig slots busy/);
      expect(logs[0]).toContain("rig-1 a: held by pid");
      b.release(); // rig-2 frees first: the rig-1-preferring waiter takes it
      const got = await waiting;
      expect(got.slot).toBe("rig-2");
      got.release();
    } finally {
      h1.kill();
      done();
    }
  });

  test("describeHolders says why a holder still holds", () => {
    const { home, done } = rigHome();
    try {
      const l = acquireRigLease("x", 600, { home, pid: DEAD, session: true, isPidAlive: () => false, ...quiet });
      const s = describeHolders(home, [l.record], Date.now(), () => false);
      expect(s).toMatch(/^rig-1 x: session lease, no rig ARK; idle takeover in 1[45]m\d\ds, expires in (9|10)m/);
      expect(describeHolders(home, [l.record], Date.now(), () => true)).toContain("its rig ARK runs");
    } finally {
      done();
    }
  });
});

describe("rig CLI helpers", () => {
  test("game commands get the slot's own pid; other commands pass through; no ARK is a clear refusal", () => {
    expect(scopeToSlot(["game", "state"], 4321)).toEqual(["game", "state", "--pid", "4321"]);
    expect(scopeToSlot(["game", "wait", "world", "--pid", "7"], 4321)).toEqual(["game", "wait", "world", "--pid", "7"]);
    expect(scopeToSlot(["status"], null)).toEqual(["status"]);
    expect(scopeToSlot(["game", "crash"], null)).toEqual(["game", "crash"]);
    expect(() => scopeToSlot(["game", "join", "x"], null)).toThrow(/no rig ARK runs in this slot/);
  });

  test("up --map/--mods/--opt become launch args and game env", () => {
    expect(launchArgsOf({ map: "TheIsland", mods: "1,2" })).toEqual(["--map", "TheIsland", "--mods", "1,2"]);
    expect(launchArgsOf({})).toEqual([]);
    expect(() => launchArgsOf({ mods: "1" })).toThrow(/--mods needs --map/);
    expect(parseOpts(["ARK_GOBJ_EMPLACE=0", "X=a=b"])).toEqual({ ARK_GOBJ_EMPLACE: "0", X: "a=b" });
    expect(() => parseOpts(["=1"])).toThrow(/NAME=value/);
  });

  test("WerFault rows match only the game's pid", () => {
    const rows = "100|C:\\Windows\\system32\\WerFault.exe -u -p 4321 -s 812\r\n101|WerFault.exe -u -p 43210 -s 1\r\n";
    expect(werFaultPids(rows, 4321)).toEqual([100]);
    expect(werFaultPids(rows, 999)).toEqual([]);
  });

  test("ab table gives each side's median", () => {
    const t = formatAb([
      { run: 1, side: "A", ok: true, seconds: 50, pid: 1, detail: "in the world" },
      { run: 1, side: "B", ok: false, seconds: 9, pid: null, detail: "[rig-1] ARK pid 2 crashed: x.dmp" },
    ]);
    expect(t).toContain("1 | B | FAILED | 9.0 | [rig-1] ARK pid 2 crashed: x.dmp");
    expect(t).toContain("A: median 50.0 s over 1 run(s)");
  });

  test("game join --testmap reads host:query_port and the password from the registry", () => {
    const maps = { rigauth: { query_port: 27042, offpc_client: true, server_password: "pw" } };
    expect(testmapJoinOf("rigauth", maps)).toEqual({ target: `${GAME_HOST}:27042`, password: "pw" });
    expect(() => testmapJoinOf("nope", maps)).toThrow(/no testmap 'nope'.*up: rigauth/);
  });
});

describe("rig live swap: a payload-only stage keeps the pair matched", () => {
  test("allowed when the slot's loader is this build's, refused otherwise", () => {
    const { home, done } = rigHome();
    try {
      const sp = slotPaths("rig-1", home);
      mkdirSync(sp.win64, { recursive: true });
      writeFileSync(join(sp.win64, "d3d11.dll"), "loader-A");
      const built = join(home, "d3d11.dll");
      writeFileSync(built, "loader-A");
      const l = acquireRigLease("swap", 600, { home, pid: process.pid, ...quiet });
      const tok = leaseEnvToken(l);
      expect(assertRigStageAllowed(sp.win64, false, { rigHome: home, envToken: tok, builtLoader: built })).toBe("rig-1");
      expect(assertRigStageAllowed(sp.win64, false, { rigHome: home, envToken: tok, builtLoader: "later" })).toBe("rig-1");
      writeFileSync(built, "loader-B");
      expect(() => assertRigStageAllowed(sp.win64, false, { rigHome: home, envToken: tok, builtLoader: built })).toThrow(/not this build's loader/);
      expect(() => assertRigStageAllowed(sp.win64, false, { rigHome: home, envToken: tok })).toThrow(/lone payload/);
    } finally {
      done();
    }
  });
});

describe("a game launched under a lease stays its holder's after the holder process exits", () => {
  test("dead holder + its running ARK: held; an accept idle game or a stray ARK: taken over", () => {
    const { home, done } = rigHome();
    try {
      const alive = (p: number) => p !== DEAD;
      const held = acquireRigLease("stage94", 600, { home, slot: "rig-2", only: true, pid: DEAD, isPidAlive: alive, ...quiet });
      const sp = slotPaths("rig-2", home);
      mkdirSync(sp.dir, { recursive: true });
      writeFileSync(sp.stateFile, JSON.stringify({ pid: 9296, startedAt: new Date(Date.now() + 1000).toISOString() }));
      const opts = { home, slot: "rig-2" as const, only: true, pid: process.pid, isPidAlive: alive, ...quiet };
      // Its game runs: not taken over (and the holder message names it).
      expect(() => acquireRigLease("me", 600, { ...opts, slotPid: () => 9296 })).toThrow(/rig-2: held by stage94/);
      // An accept run's idle session game is left for the next scenario: taken over.
      writeFileSync(join(sp.dir, "accept-session.json"), JSON.stringify({ pid: 9296, idleSince: new Date().toISOString() }));
      const acc = acquireRigLease("accept:x", 600, { ...opts, slotPid: () => 9296 });
      expect(acc.record.owner).toBe("accept:x");
      acc.release();
      rmSync(join(sp.dir, "accept-session.json"));
      // A stray ARK the lease never launched (rig.json names another pid): taken over.
      acquireRigLease("stage94", 600, { ...opts, pid: DEAD, slotPid: () => null, isPidAlive: () => true });
      expect(acquireRigLease("me", 600, { ...opts, slotPid: () => 5555 }).record.owner).toBe("me");
      expect(held.slot).toBe("rig-2");
    } finally {
      done();
    }
  });
});

describe("session stand-in holder", () => {
  test("keeps the lease pid-held for older rig code and exits once the lease stops naming it", async () => {
    const { home, done } = rigHome();
    try {
      const l = acquireRigLease("holder-proof", 600, { home, pid: process.pid, session: true, ...quiet });
      const h = spawnSessionHolder(l.paths);
      l.bindPid(h);
      await Bun.sleep(300);
      expect(isPidAlive(h)).toBe(true);
      // Pid-only lease code (before sessions) sees it held: the recorded pid is alive.
      expect(leaseStatus({ ...readLease("rig-1", home)!, session: undefined })).toBe("active");
      l.release();
      const t = Date.now();
      while (isPidAlive(h) && Date.now() - t < 10_000) await Bun.sleep(100);
      expect(isPidAlive(h)).toBe(false);
    } finally {
      done();
    }
  }, 20_000);
});

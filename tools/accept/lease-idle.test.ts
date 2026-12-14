import { expect, test } from "bun:test";
import { mkdtempSync, utimesSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { acquireRigLease, IDLE_LEASE_S, LeaseHeldError, slotPaths } from "./lease.ts";

const base = (home: string, now: number, running: boolean) => ({
  home, slot: "rig-1" as const, only: true, branch: "t3/x", now: () => now, isPidAlive: () => true, slotRunning: () => running, log: () => {},
});

test("an idle lease (no rig ARK, no activity for IDLE_LEASE_S) is taken over; a busy or recent one is not", () => {
  const home = mkdtempSync(join(tmpdir(), "rig-idle-"));
  const t0 = Date.now();
  acquireRigLease("tiny-joins", 7200, { ...base(home, t0, false), pid: 111 });
  const old = (t0 - (IDLE_LEASE_S + 60) * 1000) / 1000;
  const p = slotPaths("rig-1", home);
  utimesSync(p.leaseFile, old, old);
  const later = t0 + (IDLE_LEASE_S + 60) * 1000;
  // Its game is running: never idle.
  expect(() => acquireRigLease("accept", 600, { ...base(home, later, true), pid: 222 })).toThrow(LeaseHeldError);
  // Recent activity: not idle yet.
  expect(() => acquireRigLease("accept", 600, { ...base(home, t0 + 60_000, false), pid: 222 })).toThrow(LeaseHeldError);
  // No game, idle past the window: taken over.
  const l = acquireRigLease("accept", 600, { ...base(home, later, false), pid: 222 });
  expect(l.slot).toBe("rig-1");
});

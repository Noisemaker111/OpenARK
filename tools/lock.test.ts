import { describe, expect, test } from "bun:test";
import { existsSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pidAlive, readLock, releaseLock, takeLock } from "./lock.ts";

const tmp = () => join(mkdtempSync(join(tmpdir(), "openark-lock-")), "x.lock");
const me = (pid: number, run = "r1") => ({ pid, run, at: "2026-12-14T17:44:25Z" });

describe("pid lock", () => {
  test("a second holder refuses at once while the first one's pid is alive, naming it", () => {
    const f = tmp();
    expect(takeLock(f, me(process.pid)).ok).toBe(true);
    const second = takeLock(f, me(process.pid + 1, "r2"));
    expect(second.ok).toBe(false);
    if (!second.ok) expect(second.why).toMatch(new RegExp(`pid ${process.pid}, run r1`));
    releaseLock(f);
    expect(existsSync(f)).toBe(false);
    expect(takeLock(f, me(process.pid, "r3")).ok).toBe(true);
  });

  test("a killed holder's lock (pid gone) is taken over", () => {
    const f = tmp();
    writeFileSync(f, JSON.stringify(me(4242)));
    expect(takeLock(f, me(process.pid, "r2"), () => false).ok).toBe(true);
    expect(readLock(f)?.run).toBe("r2");
  });

  test("an unreadable lock counts as held (a holder between create and write)", () => {
    const f = tmp();
    writeFileSync(f, "");
    expect(takeLock(f, me(process.pid), () => false).ok).toBe(false);
  });

  test("release leaves another holder's lock alone", () => {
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
});

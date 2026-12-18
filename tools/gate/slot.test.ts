import { describe, expect, test } from "bun:test";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { holders, tryClaim } from "./slot.ts";

const me = (pid: number) => ({ pid, cwd: `/w/${pid}`, since: "2026-12-18T00:00:00Z" });

describe("gate slots", () => {
  test("at most N gates hold a slot; the next one waits", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "gate-"));
    const live = () => true;
    expect(tryClaim(dir, me(1), 2, live)).toContain("slot-1");
    expect(tryClaim(dir, me(2), 2, live)).toContain("slot-2");
    expect(tryClaim(dir, me(3), 2, live)).toBeNull();
    expect(holders(dir).map((h) => h.pid).sort()).toEqual([1, 2]);
  });

  test("a slot whose holder process died is reclaimed", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "gate-"));
    writeFileSync(path.join(dir, "slot-1.json"), JSON.stringify(me(111)));
    const file = tryClaim(dir, me(2), 1, (pid) => pid !== 111);
    expect(file).toContain("slot-1");
    expect(holders(dir)[0]!.pid).toBe(2);
  });
});

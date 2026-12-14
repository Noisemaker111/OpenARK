import { describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { closeDue, ensureLoaderLoads, loaderStateProblem, type Session, sessionMismatch } from "./session.ts";

const s: Session = { slot: "rig-1", tree: "t1", built: { version: "v0.1.16", sha12: "d61046ce769b" }, pid: 45984, at: "2026-12-14T17:45:00Z" };

describe("one boot per accept run", () => {
  test("a later scenario reuses the session only for the same tree and the same running pid", () => {
    expect(sessionMismatch(s, "t1", 45984)).toBeNull();
    expect(sessionMismatch(s, "t2", 45984)).toMatch(/checkout changed/);
    expect(sessionMismatch(s, "t1", null)).toMatch(/is gone/);
    expect(sessionMismatch(s, "t1", 51176)).toMatch(/runs pid 51176/);
    expect(sessionMismatch(null, "t1", 45984)).toMatch(/no session/);
  });
});

describe("a fresh launch never inherits a rolled-back loader state", () => {
  test("the states that made the rig run v1015 while v1016 was built are caught", () => {
    expect(loaderStateProblem({ active_version: 1016, pending_probe: 0, failed_versions: [] }, 1016)).toBeNull();
    expect(loaderStateProblem({ active_version: 1016, pending_probe: 1016 }, 1016)).toMatch(/pending_probe v1016/);
    expect(loaderStateProblem({ active_version: 1015, failed_versions: [1016] }, 1016)).toMatch(/v1016 in failed_versions.*active_version v1015/);
    expect(loaderStateProblem(null, 1016)).toBeNull();
  });

  test("the slot's state.json is reset to the staged build and the reason returned", () => {
    const win64 = mkdtempSync(join(tmpdir(), "rig-win64-"));
    mkdirSync(join(win64, "ark-payload"));
    const f = join(win64, "ark-payload", "state.json");
    writeFileSync(f, JSON.stringify({ active_version: 1015, highest_version: 1016, pending_probe: 1016, failed_versions: [1016] }));
    expect(ensureLoaderLoads(win64, 1016)).toMatch(/pending_probe/);
    const st = JSON.parse(readFileSync(f, "utf8"));
    expect(st).toMatchObject({ active_version: 1016, pending_probe: 0, failed_versions: [] });
    expect(ensureLoaderLoads(win64, 1016)).toBeNull();
  });

  test("an older active version left by another branch (highest below the build) is reset to a state the launcher accepts", () => {
    const win64 = mkdtempSync(join(tmpdir(), "rig-win64-"));
    mkdirSync(join(win64, "ark-payload"));
    const f = join(win64, "ark-payload", "state.json");
    // Dec 14 18:20Z: the launch refused "highest_version 1015 < active_version 1016" after a reset that set only active.
    writeFileSync(f, JSON.stringify({ active_version: 1015, highest_version: 1015, pending_probe: 0, failed_versions: [] }));
    expect(ensureLoaderLoads(win64, 1016)).toMatch(/active_version v1015/);
    const st = JSON.parse(readFileSync(f, "utf8"));
    expect(st.active_version).toBe(1016);
    expect(st.highest_version).toBeGreaterThanOrEqual(st.active_version);
  });
});

describe("the idle closer", () => {
  const t = Date.parse("2026-12-14T18:10:00Z");
  test("closes only the same game, idle for the whole window", () => {
    const idle = { ...s, idleSince: "2026-12-14T18:08:30Z" };
    expect(closeDue(idle, s.pid, 90, t)).toBe(true);
    expect(closeDue(idle, s.pid, 120, t)).toBe(false); // a newer pass moved idleSince on
    expect(closeDue(idle, 1234, 90, t)).toBe(false); // the slot runs another game now
    expect(closeDue(s, s.pid, 90, t)).toBe(false); // in use by a scenario (no idle mark)
    expect(closeDue(null, s.pid, 90, t)).toBe(false);
  });
});

test("the session key follows the rig-covered files only (a tools/ edit outside them keeps the game)", () => {
  const { treeNow } = require("./session.ts") as typeof import("./session.ts");
  const root = require("node:path").resolve(import.meta.dir, "../..");
  const k = treeNow(root);
  expect(k).toMatch(/^\d+:[0-9a-f]{20}$/);
  expect(treeNow(root)).toBe(k);
});

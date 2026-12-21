// The PC runs one test gate at a time (gate/slot.ts). Dec 21: six `ready`/`land` gates ran at once at 99% CPU and
// each took 30+ min. These start real tools/check.ts processes together (OPENARK_GATE_PROBE_MS holds the slot the way
// a real run does, without running suites) in a private slot dir, so they never touch the gate this test runs inside.
import { describe, expect, test } from "bun:test";
import { mkdtempSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { slotHolder, SLOT_ENV, takeSlot, waiting } from "./slot.ts";

const root = path.resolve(import.meta.dir, "..", "..");
const check = path.join(root, "tools", "check.ts");

function gate(dir: string, holdMs: number) {
  const p = Bun.spawn([process.execPath, check], {
    cwd: root,
    stdout: "pipe",
    stderr: "pipe",
    env: { ...process.env, OPENARK_GATE_SLOT_DIR: dir, OPENARK_GATE_PROBE_MS: String(holdMs), [SLOT_ENV]: "" },
  });
  let out = "";
  const seen: { re: RegExp; resolve: () => void }[] = [];
  const done = (async () => {
    const dec = new TextDecoder();
    for await (const chunk of p.stdout) {
      out += dec.decode(chunk);
      for (const s of seen.filter((x) => x.re.test(out))) s.resolve();
    }
    await p.exited;
    return out;
  })();
  const when = (re: RegExp) => new Promise<void>((resolve) => (re.test(out) ? resolve() : seen.push({ re, resolve })));
  return { p, done, when };
}

const span = (out: string) => {
  const enter = Number(/gate-probe enter (\d+)/.exec(out)?.[1]);
  const leave = Number(/gate-probe leave (\d+)/.exec(out)?.[1]);
  return { enter, leave };
};

describe("one test gate on the PC at a time", () => {
  test("two gates started together never overlap; the second waits in line and says for whom", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "openark-slot-"));
    const a = gate(dir, 1500);
    const b = gate(dir, 1500);
    const [oa, ob] = await Promise.all([a.done, b.done]);
    expect(await a.p.exited).toBe(0);
    expect(await b.p.exited).toBe(0);
    const [first, second] = [span(oa), span(ob)].sort((x, y) => x.enter - y.enter);
    expect(first!.enter).toBeGreaterThan(0);
    expect(second!.enter).toBeGreaterThan(0);
    // The second gate starts only after the first one ended.
    expect(second!.enter).toBeGreaterThanOrEqual(first!.leave);
    expect(`${oa}\n${ob}`).toMatch(/waiting for the PC's one test gate: check\.ts in .+ \(pid \d+\) has it since .+; you are #1 in line/);
  }, 30_000);

  test("a gate killed while holding the slot does not strand the line", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "openark-slot-"));
    const a = gate(dir, 120_000);
    await a.when(/gate-probe enter/);
    const b = gate(dir, 10);
    await b.when(/waiting for the PC's one test gate/);
    if (process.platform === "win32") Bun.spawnSync(["taskkill", "/PID", String(a.p.pid), "/T", "/F"]);
    else a.p.kill("SIGKILL");
    const ob = await b.done;
    expect(await b.p.exited).toBe(0);
    expect(ob).toMatch(/gate-probe leave/);
  }, 30_000);

  test("a dead waiter's ticket is cleared; a holder's own child run does not queue behind it", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "openark-slot-"));
    mkdirSync(path.join(dir, "tickets"), { recursive: true });
    writeFileSync(path.join(dir, "tickets", "000000000000001-dead.json"), JSON.stringify({ pid: 999_999_9, label: "dead", at: "", token: "x", cwd: "" }));
    expect(waiting(dir)).toEqual([]);
    process.env.OPENARK_GATE_SLOT_DIR = dir;
    try {
      const held = await takeSlot(root, "parent", () => {});
      expect(slotHolder(dir)?.label).toBe("parent");
      process.env[SLOT_ENV] = held.env[SLOT_ENV];
      const child = await takeSlot(root, "child", () => {});
      expect(child.waitedMs).toBe(0);
      expect(slotHolder(dir)?.label).toBe("parent");
      delete process.env[SLOT_ENV];
      held.release();
      expect(slotHolder(dir)).toBeNull();
    } finally {
      delete process.env.OPENARK_GATE_SLOT_DIR;
    }
  });

  test("check.ts takes the slot before it installs, builds or runs anything", () => {
    const src = readFileSync(check, "utf8");
    const take = src.indexOf("await takeSlot(");
    expect(take).toBeGreaterThan(0);
    for (const later of ["missingDeps(cwd)", "new Pool(", "cargoLane("]) expect(src.indexOf(later, src.indexOf("if (import.meta.main"))).toBeGreaterThan(take);
  });
});

import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { finalLine } from "./box.ts";
import { downScript, launchScript, parseStatus, sections, statusScript } from "./remote.ts";
import { hostBusy, hostScript, type HostSnap, LEASE_FILE, parseHost, type RunPlan, unitOf } from "./steps.ts";
import { type Exec, runPlan, type WaveHooks } from "./wave.ts";

const host = (o: Partial<HostSnap> = {}): HostSnap => ({ load1: 3.2, cores: 8, mem_available_mb: 30000, swap_used_mb: 9000, swapout_kbps: 0, testmaps: [], ...o });

describe("host preflight", () => {
  test("reads the host's numbers and testmaps", () => {
    const h = parseHost("HOST 13.72 8 17379 9856 12 3.41\nTESTMAP par-nkce46-a\nTESTMAP tk-s30\n");
    expect(h).toEqual({ load1: 13.72, cores: 8, mem_available_mb: 17379, swap_used_mb: 9856, swapout_kbps: 12, cpu_some_avg10: 3.41, testmaps: ["par-nkce46-a", "tk-s30"] });
    expect(parseHost("HOST 13.72 8 17379 9856 12 -").cpu_some_avg10).toBeNull();
    expect(parseHost("HOST 13.72 8 17379 9856 12").cpu_some_avg10).toBeNull();
    expect(() => parseHost("bash: ark: command not found")).toThrow(/no HOST line/);
  });
  test("the preflight reads CPU pressure from the testmaps' own slice, the ark login's app.slice", () => {
    expect(hostScript()).toContain("/sys/fs/cgroup/user.slice/user-$u.slice/user@$u.service/app.slice/cpu.pressure");
    expect(hostScript()).toContain("${psi:--}");
  });
  test("a crowded, paging host or another parity run's testmaps hold the wave; other testmaps are only listed", () => {
    expect(hostBusy(host({ testmaps: ["tk-s30", "wd1", "par-abc123-1a"] }), "par-abc123-")).toEqual([]);
    // Load from idle-weight work (agents, MC servers, builds) never holds a wave: only the testmaps' own CPU wait does.
    expect(hostBusy(host({ load1: 14.9, cpu_some_avg10: 2.1 }), "par-x-")).toEqual([]);
    expect(hostBusy(host({ load1: 41.7, cpu_some_avg10: 11 }), "par-x-")).toEqual([]);
    expect(hostBusy(host({ load1: 3, cpu_some_avg10: 22.5 }), "par-x-")).toEqual(["testmaps waited for CPU 22.5% of the last 10 s (limit 20%)"]);
    // No pressure file (not cgroup v2): load average is the judge, as before.
    expect(hostBusy(host({ load1: 13.7 }), "par-x-")).toEqual(["load 13.7 on 8 cores (limit 8; no testmap CPU pressure reading)"]);
    expect(hostBusy(host({ swapout_kbps: 9000 }), "par-x-").join()).toMatch(/paging out 9000 KB\/s/);
    expect(hostBusy(host({ testmaps: ["par-nkce46-a", "par-nkce46-b"] }), "par-x-")).toEqual(["another parity run's testmaps are up: par-nkce46-a, par-nkce46-b"]);
  });
});

const plan: RunPlan = {
  id: "abc123",
  at: "2026-12-14T20:00:00.000Z",
  commit: "f00",
  owner: { host: "pc", root: "C:/w" },
  map: "TheIsland",
  empty: 20,
  route: 40,
  seed: 1,
  keep: false,
  build: { arkfix: "/srv/ark/x/libarkfix.so", livemods: "/srv/ark/x/liblivemods.so", hashes: { arkfix: "a".repeat(64), livemods: "b".repeat(64) } },
  waitS: 60,
  hash_v: 2,
  cases: [{ id: "arkfix-defaults", says: "s", expect: "pass", code_hash: "h", a: { mask: "0", idle: 1, reclaims: false }, b: { mask: "ff", idle: 1, reclaims: false } }],
};

describe("launch on the box", () => {
  test("the run starts under systemd-run inside the measurement lease, with a teardown on stop", () => {
    const s = launchScript(plan);
    expect(s).toContain(`--unit=${unitOf("abc123")}`);
    expect(s).toContain(`flock ${LEASE_FILE} bun $d/box.js $d`);
    expect(s).toContain("'ExecStopPost=/bin/bash /srv/ark/parity/runs/abc123/down.sh'");
    expect(s).toContain('"state": "queued"');
    expect(launchScript({ ...plan, keep: true })).not.toContain("ExecStopPost");
  });
  test("down removes only this run's testmaps", () => {
    expect(downScript("abc123")).toContain(`index($1, "par-abc123-") == 1`);
  });
  test("status lists the lease and each run's state and last lines", () => {
    expect(statusScript("abc123")).toContain("/srv/ark/parity/runs/$r/status.json");
    const out = `@@FILE lease\n{"id":"abc123","since":"2026-12-14T20:00:00Z","owner":{"host":"pc","root":"C:/w"}}\n@@FILE run/abc123/active\n{"id":"abc123","state":"measuring","step":"300 s of world time","wave":1,"cases":["arkfix-defaults"],"testmaps":[],"owner":{"host":"pc","root":"C:/w"},"started":"","updated":"","summary":[]}\n@@FILE log/abc123\n[1s] a\n[2s] b\n@@END\n`;
    const s = parseStatus(out);
    expect(s.lease?.id).toBe("abc123");
    expect(s.runs).toHaveLength(1);
    expect(s.runs[0]).toMatchObject({ id: "abc123", active: "active", status: { state: "measuring" }, log: ["[1s] a", "[2s] b"] });
    expect(sections("@@FILE records/0-x.json\n{}\n@@END\n")).toEqual({ "records/0-x.json": "{}\n" });
  });
  test("a run ends with one PARITY line", () => {
    expect(finalLine("abc123", "done", { summary: ["PASS arkfix-defaults | CPU"], unexpected: [] })).toBe("PARITY abc123 DONE: PASS arkfix-defaults | CPU");
    expect(finalLine("abc123", "failed", null, "testmaps did not boot what this run asked for")).toBe("PARITY abc123 FAILED: testmaps did not boot what this run asked for");
  });
});

// A fake host: answers each step's bash the way the box does. Its routes move 30 dinos a second
// near the route, above the floor (floor.ts) a stock route must clear to count.
const fixture = readFileSync(resolve(import.meta.dir, "fixture.jsonl"), "utf8");
function probeFile(moving: number): string {
  const [start, s0, end] = fixture.trim().split("\n").map((l) => JSON.parse(l));
  const rows = [{ ...start, empty_secs: 20, route_secs: 40, world_time: 1000, waypoints: [[1, 2, 3], [4, 5, 6]] }];
  for (let t = 0; t < 60; t++) {
    const g = { total: 1000, tamed: 50, awake: 44, moving, speed_sum: moving * 300 };
    rows.push({ ...s0, t, phase: t < 20 ? "empty" : "route", world_time: 1000 + t, dinos: g, near: g });
  }
  return `${[...rows, { kind: "player", ok: true }, end].map((r) => JSON.stringify(r)).join("\n")}\n`;
}

function fakeHost(bootedMaskB: string, calls: string[]): Exec {
  return async (cmd) => {
    calls.push(cmd);
    if (cmd.includes("pswpout")) return "HOST 3.1 8 30000 9000 0\nTESTMAP wd1\n";
    if (cmd.includes("sha256sum /srv/ark/server")) return `${"c".repeat(64)}\n${"c".repeat(64)}\n`;
    if (cmd.includes("echo \"BOOT")) {
      const names = [...cmd.matchAll(/echo "BOOT (\S+)/g)].map((m) => m[1]!);
      return names.map((n) => (n.endsWith("a") ? `BOOT ${n} ${"a".repeat(64)} ${"b".repeat(64)} 0 0` : `BOOT ${n} ${"a".repeat(64)} ${"b".repeat(64)} ${bootedMaskB} ${bootedMaskB}`)).join("\n");
    }
    if (cmd.includes("SETTLE")) return "HZ 100 BTIME 1000\nSETTLE A 2000.0 500 100 4000000 3000000\nSETTLE B 2000.0 500 100 4000000 3000000\n";
    if (cmd.includes("printf 'peek")) {
      const peek = JSON.stringify({ kind: "peek", world_time: 990, candidates: [["d1", 1, 2, 3], ["d2", 4, 5, 6]] });
      return `@@A\n${peek}\n@@B\n${peek}\n@@END\n`;
    }
    if (cmd.includes("snap start")) return `HZ 100 PIDS 1 2\nSNAP start A 1.0 0 4000000 3000000\nSNAP route A 21.0 400 4000000 3000000\nSNAP end A 61.0 1200 4000000 3000000\nSNAP start B 1.0 0 4000000 3000000\nSNAP route B 21.0 380 4000000 3000000\nSNAP end B 61.0 1100 4000000 3000000\nSAVE A 100\nSAVE B 100\n@@A\n${probeFile(30)}@@B\n${probeFile(30)}@@END\n`;
    return "";
  };
}

const hooks = (): WaveHooks & { lines: string[] } => {
  const lines: string[] = [];
  return { lines, say: (m) => lines.push(m), status: () => {}, stopping: () => false };
};

describe("a wave on the box", () => {
  test("measures, writes a record with the host snapshot, and tears its testmaps down", async () => {
    const calls: string[] = [];
    const r = await runPlan(plan, fakeHost("ff", calls), hooks());
    expect(r.unexpected).toEqual([]);
    expect(r.records).toHaveLength(1);
    expect(r.records[0]).toMatchObject({ case: "arkfix-defaults", pass: true, hash_v: 2, code_hash: "h", host: { start: { load1: 3.1, testmaps: ["wd1"] } } });
    expect(r.summary[0]).toMatch(/^PASS arkfix-defaults/);
    expect(Object.keys(r.files).sort()).toEqual(["w1-a", "w1-b"]);
    expect(calls.at(-1)).toBe("ark testmap down par-abc123-1a --purge; ark testmap down par-abc123-1b --purge");
  });
  test("a wrong booted mask fails the run before anything is measured, and still tears down", async () => {
    const calls: string[] = [];
    await expect(runPlan(plan, fakeHost("ffffffffffffffff", calls), hooks())).rejects.toThrow(/did not boot what this run asked for[\s\S]*ARKFIX_MASK ffffffffffffffff, asked ff/);
    expect(calls.some((c) => c.includes("snap start"))).toBe(false);
    expect(calls.at(-1)).toContain("ark testmap down par-abc123-1a --purge");
  });
  test("a side with its own tick rate boots at it and the record keeps it (tick-vs-stock-30)", async () => {
    const calls: string[] = [];
    const ticked: RunPlan = { ...plan, cases: [{ ...plan.cases[0]!, id: "tick-vs-stock-30", a: { mask: "0", idle: 1, tick: 30, reclaims: false }, b: { mask: "ff", idle: 1, tick: 120, reclaims: false } }] };
    const r = await runPlan(ticked, fakeHost("ff", calls), hooks());
    const up = calls.find((c) => c.includes("ark testmap up par-abc123-1a"))!;
    expect(up).toContain("NetServerMaxTickRate=30");
    expect(up).toContain("NetServerMaxTickRate=120");
    expect(r.records[0]).toMatchObject({ a: { mask: "0", idle: 1, tick: 30 }, b: { mask: "ff", idle: 1, tick: 120 } });
  });
  test("a stop asked for before a wave starts none", async () => {
    const calls: string[] = [];
    await expect(runPlan(plan, fakeHost("ff", calls), { ...hooks(), stopping: () => true })).rejects.toThrow("stopped");
    expect(calls).toEqual([]);
  });
});

describe("run --background returns at once; the launcher's log says where it is", () => {
  test("building while the launcher lives, launched once it says so, failed when it says so or dies silent", async () => {
    const { launchState } = await import("./run.ts");
    expect(launchState("[19:40:01] building arkfix + livemods (release) on the box\n", true)).toEqual({ state: "building", line: "[19:40:01] building arkfix + livemods (release) on the box" });
    expect(launchState("[19:40:01] building\n[19:41:40] LAUNCHED openark-parity-abc123\n", false)).toBe(null);
    expect(launchState("[19:40:01] building\n[19:41:40] LAUNCH FAILED: remote step failed (exit 1)\n", false)?.state).toBe("failed");
    expect(launchState("[19:40:01] building\n", false)).toEqual({ state: "failed", line: "LAUNCH FAILED: the launcher exited without launching ([19:40:01] building)" });
  });
});

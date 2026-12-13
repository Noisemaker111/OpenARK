// Offline tests for `vps.ts cpu-priority`: policy parsing from the real installer script, probe parsing, verdicts, bench output.
import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import {
  classifyCgroup,
  CPU_PRIORITY_SCRIPT,
  cpuPriorityVerdict,
  formatCpuPriorityLine,
  loadCpuPolicy,
  parseBenchArgs,
  parseBenchOutput,
  parseCpuPolicy,
  parseCpuPriorityProbe,
} from "./cpu-priority.ts";

const LIVE_PROBE = String.raw`weight map_slice 10000
weight system 100
weight user 10
proc 341362 /user.slice/user-997.slice/user@997.service/app.slice/ark-test-stage-theisland.service
proc 4098542 /system.slice/system-ark\x2dmap.slice/ark-map@TheIsland.service
proc 4098608 /system.slice/system-ark\x2dmap.slice/ark-map@Gen2.service`;

describe("cpu-priority policy", () => {
  test("the installer script carries both weights, and they put maps first", () => {
    const policy = loadCpuPolicy();
    expect(policy.mapSliceWeight).toBe(10000);
    expect(policy.sessionWeight).toBeLessThan(100);
  });

  test("the script sets the slices it names with the numbers it declares", () => {
    const s = readFileSync(CPU_PRIORITY_SCRIPT, "utf8");
    expect(s).toContain(String.raw`systemctl set-property 'system-ark\x2dmap.slice' CPUWeight=$MAP_SLICE_WEIGHT`);
    expect(s).toContain("systemctl set-property user.slice CPUWeight=$SESSION_WEIGHT");
    const code = s.split("\n").filter((l) => !l.trimStart().startsWith("#")).join("\n");
    expect(code).not.toMatch(/CPUQuota|nice |restart|stop /);
  });

  test("a script without a weight fails loudly", () => {
    expect(() => parseCpuPolicy("SESSION_WEIGHT=10\n")).toThrow(/MAP_SLICE_WEIGHT/);
  });
});

describe("cpu-priority probe", () => {
  test("parses weights and classifies each server by its cgroup", () => {
    const p = parseCpuPriorityProbe(LIVE_PROBE);
    expect(p.weights).toEqual({ mapSlice: 10000, system: 100, user: 10 });
    expect(p.servers.map((s) => [s.kind, s.name])).toEqual([
      ["test", "stage-theisland"],
      ["map", "TheIsland"],
      ["map", "Gen2"],
    ]);
  });

  test("an ark-map@ unit outside the map slice is not a map", () => {
    expect(classifyCgroup("/user.slice/ark-map@TheIsland.service").kind).toBe("other");
  });

  test("verdict is ok on the applied box and names each gap otherwise", () => {
    const policy = { mapSliceWeight: 10000, sessionWeight: 10 };
    expect(cpuPriorityVerdict(parseCpuPriorityProbe(LIVE_PROBE), policy)).toEqual({ ok: true, problems: [] });

    const before = parseCpuPriorityProbe(LIVE_PROBE.replace("map_slice 10000", "map_slice 100").replace("user 10", "user 100"));
    const v = cpuPriorityVerdict(before, policy);
    expect(v.ok).toBe(false);
    expect(v.problems).toEqual(["map slice weight 100 (want 10000)", "user.slice weight 100 (want 10)"]);
    expect(formatCpuPriorityLine(before, policy)).toContain("cpu-priority apply");

    const stray = parseCpuPriorityProbe(`${LIVE_PROBE}\nproc 7 /user.slice/user-1000.slice/session-3.scope`);
    expect(cpuPriorityVerdict(stray, policy).problems).toEqual([
      "ShooterGameServer pid 7 outside ark-map@ and testmaps (/user.slice/user-1000.slice/session-3.scope)",
    ]);
  });

  test("no map running: the missing map slice is not a problem", () => {
    const p = parseCpuPriorityProbe("weight map_slice -\nweight system 100\nweight user 10");
    expect(cpuPriorityVerdict(p, { mapSliceWeight: 10000, sessionWeight: 10 }).ok).toBe(true);
  });
});

describe("cpu-priority bench", () => {
  test("args default to TheIsland and reject shell-unsafe map names", () => {
    expect(parseBenchArgs([])).toEqual({ map: "TheIsland", heartbeats: 3, crate: "arkfix", workspace: "/srv/ark/dev-build-live/ark-render", json: false });
    expect(parseBenchArgs(["--map", "Gen2", "--heartbeats", "5"]).heartbeats).toBe(5);
    expect(() => parseBenchArgs(["--map", "x;rm"])).toThrow(/bad map/);
  });

  test("summarizes heartbeats and cgroup usage per window", () => {
    const hb = (hz: number, mean: number, gapMax: number) =>
      JSON.stringify({ kind: "heartbeat", tick_hz: hz, mean_ms: mean, p99_ms: mean * 2, gap_p99_ms: mean * 2, gap_max_ms: gapMax });
    const raw = [
      `hb idle ${hb(100, 9, 30)}`,
      `hb idle ${hb(98, 10, 40)}`,
      "usage idle 120000 120000000 600000000 240000000",
      "sched idle 96000000000 2400000000",
      `hb load ${hb(60, 16, 200)}`,
      "usage load 120000 110000000 900000000 200000000",
      "builds 1",
    ].join("\n");
    const r = parseBenchOutput(raw);
    expect(r.errors).toEqual([]);
    expect(r.builds).toBe(1);
    expect(r.idle?.ticks).toEqual({ n: 2, tick_hz: 99, mean_ms: 9.5, p99_ms: 19, gap_p99_ms: 19, gap_max_ms: 40 });
    expect(r.idle?.cores).toEqual({ maps: 1, user: 5, system: 2 });
    expect(r.idle?.gameThread).toEqual({ cpu_ms_per_s: 800, wait_ms_per_s: 20 });
    expect(r.load?.gameThread).toBeNull();
    expect(r.load?.ticks?.tick_hz).toBe(60);
    expect(r.load?.cores.user).toBe(7.5);
  });

  test("remote errors surface", () => {
    expect(parseBenchOutput("err no /srv/ark/maps/X/server-diag.jsonl").errors).toEqual(["no /srv/ark/maps/X/server-diag.jsonl"]);
  });
});

import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { finalLine } from "./box.ts";
import { computeSpilloverArgs, downScript, launchScript, needsSpillover, overflowHosts, parseStatus, sections, statusScript } from "./remote.ts";
import {
  claimCpusScript,
  CPU_CLAIMS_DIR,
  groupByBaseline,
  hostBusy,
  hostScript,
  type HostSnap,
  orderCpuCandidates,
  parseClaimCpus,
  parseCpuList,
  parseCpuTopology,
  parseHost,
  pickCpuPins,
  pinCpuScript,
  ramSlots,
  releaseCpusScript,
  type RunPlan,
  unitOf,
  waitHostEventScript,
} from "./steps.ts";
import { type Exec, runPlan, type WaveHooks } from "./wave.ts";

const host = (o: Partial<HostSnap> = {}): HostSnap => ({ load1: 3.2, cores: 8, mem_available_mb: 30000, swap_used_mb: 9000, swapout_kbps: 0, testmaps: [], ...o });

describe("host preflight (lockless concurrent)", () => {
  test("reads host numbers, CPU topology, live pins, and testmaps", () => {
    const out = [
      "HOST 13.72 8 17379 9856 12 3.41",
      "CPU 0 0",
      "CPU 1 1",
      "CPU 2 2",
      "CPU 3 3",
      "CPU 4 0",
      "CPU 5 1",
      "CPU 6 2",
      "CPU 7 3",
      "PIN ark-test-par-abc123-1a.service 0",
      "PIN claim-par-abc123-1b 1",
      "TESTMAP par-nkce46-a",
      "TESTMAP tk-s30",
      "",
    ].join("\n");
    const h = parseHost(out);
    expect(h).toEqual({
      load1: 13.72,
      cores: 8,
      mem_available_mb: 17379,
      swap_used_mb: 9856,
      swapout_kbps: 12,
      cpu_some_avg10: 3.41,
      testmaps: ["par-nkce46-a", "tk-s30"],
      cpu_topology: [[0, 4], [1, 5], [2, 6], [3, 7]],
      pinned_cpus: [0, 1],
    });
    expect(parseHost("HOST 13.72 8 17379 9856 12 -").cpu_some_avg10).toBeNull();
    expect(parseHost("HOST 13.72 8 17379 9856 12").cpu_some_avg10).toBeNull();
    expect(() => parseHost("bash: ark: command not found")).toThrow(/no HOST line/);
  });

  test("preflight reads app.slice CPU pressure and CPU topology", () => {
    const s = hostScript();
    expect(s).toContain("/sys/fs/cgroup/user.slice/user-$u.slice/user@$u.service/app.slice/cpu.pressure");
    expect(s).toContain("lscpu -p=CPU,CORE");
    expect(s).toContain(CPU_CLAIMS_DIR);
  });

  test("concurrent parity testmaps NEVER block a new run; only CPU starvation or swap thrashing does", () => {
    // Another parity run's testmaps up is normal in concurrent mode.
    expect(hostBusy(host({ testmaps: ["par-nkce46-a", "par-nkce46-b", "tk-s30", "wd1"] }), "par-x-")).toEqual([]);
    // Idle-weight load never holds a wave: only the testmaps' own CPU wait does.
    expect(hostBusy(host({ load1: 14.9, cpu_some_avg10: 2.1 }), "par-x-")).toEqual([]);
    expect(hostBusy(host({ load1: 41.7, cpu_some_avg10: 11 }), "par-x-")).toEqual([]);
    expect(hostBusy(host({ load1: 3, cpu_some_avg10: 22.5 }), "par-x-")).toEqual(["testmaps waited for CPU 22.5% of the last 10 s (limit 20%)"]);
    // No pressure file (not cgroup v2): load average is the fallback judge.
    expect(hostBusy(host({ load1: 13.7 }), "par-x-")).toEqual(["load 13.7 on 8 cores (limit 8; no testmap CPU pressure reading)"]);
    expect(hostBusy(host({ swapout_kbps: 9000 }), "par-x-").join()).toMatch(/paging out 9000 KB\/s/);
  });
});

describe("disjoint CPU pinning and topology", () => {
  test("parses CPU list syntax and physical-core-first ordering", () => {
    expect(parseCpuList("0,4,2-3")).toEqual([0, 2, 3, 4]);
    const topo = parseCpuTopology("CPU 0 0\nCPU 1 1\nCPU 2 2\nCPU 3 3\nCPU 4 0\nCPU 5 1\nCPU 6 2\nCPU 7 3\n");
    expect(topo).toEqual([[0, 4], [1, 5], [2, 6], [3, 7]]);
    expect(orderCpuCandidates(topo)).toEqual([0, 1, 2, 3, 4, 5, 6, 7]);
    // First 4 testmaps land on 4 disjoint physical cores; next 2 take unused HT siblings.
    expect(pickCpuPins(topo, new Set(), 4)).toEqual(["0", "1", "2", "3"]);
    expect(pickCpuPins(topo, new Set([0, 1]), 2)).toEqual(["2", "3"]);
    expect(pickCpuPins(topo, new Set([0, 1, 2, 3]), 2)).toEqual(["4", "5"]);
    expect(pickCpuPins(topo, new Set([0, 1, 2, 3, 4, 5, 6]), 2)).toBeNull();
  });

  test("claim/pin/release scripts use atomic noclobber claims and systemd AllowedCPUs (no flock)", () => {
    const topo = [[0, 4], [1, 5], [2, 6], [3, 7]];
    const claim = claimCpusScript("abc123", ["par-abc123-1a", "par-abc123-1b"], topo);
    expect(claim).toContain("set -o noclobber");
    expect(claim).not.toContain("flock");
    expect(claim).toContain("for c in 0 1 2 3 4 5 6 7");
    expect(parseClaimCpus("CLAIMED par-abc123-1a 0\nCLAIMED par-abc123-1b 1\n")).toEqual({ "par-abc123-1a": "0", "par-abc123-1b": "1" });
    expect(parseClaimCpus("NOCPUS 1/2\n")).toBeNull();

    const pin = pinCpuScript("par-abc123-1a", "2");
    expect(pin).toContain("systemctl --user set-property --runtime ark-test-par-abc123-1a.service AllowedCPUs=2");
    expect(pin).toContain("taskset -apc 2");

    const rel = releaseCpusScript("abc123", ["par-abc123-1a"]);
    expect(rel).toContain(CPU_CLAIMS_DIR);
    expect(rel).toContain("'abc123'");
  });

  test("event-driven wait uses journald unit stop events, never sleep 25 polling", () => {
    const w = waitHostEventScript(30);
    expect(w).toContain("journalctl --user -n 0 -f");
    expect(w).not.toContain("sleep ");
    const waveSrc = readFileSync(resolve(import.meta.dir, "wave.ts"), "utf8");
    expect(waveSrc).not.toMatch(/exec\([^)]*sleep\s+/);
    expect(waveSrc).not.toContain("HOST_RECHECK_S");
  });
});

describe("off-box spillover decisions", () => {
  test("spills when build-box RAM, CPUs or busy flags are saturated; stays on build-box when room exists", () => {
    expect(needsSpillover({ busy: [], ramMaps: 6, freeCpus: 8 }, 4)).toEqual({ spill: false, reasons: [] });
    expect(needsSpillover({ busy: [], ramMaps: 1, freeCpus: 8 }, 2).spill).toBe(true);
    expect(needsSpillover({ busy: [], ramMaps: 6, freeCpus: 1 }, 2).spill).toBe(true);
    expect(needsSpillover({ busy: ["paging out 5000 KB/s"], ramMaps: 6, freeCpus: 8 }, 2).spill).toBe(true);
    expect(overflowHosts({})).toEqual(["game-server"]);
    expect(overflowHosts({ ARK_PARITY_OVERFLOW_HOSTS: "" })).toEqual([]);
    expect(overflowHosts({ ARK_PARITY_OVERFLOW_HOSTS: "cloud-box, gcp-ark, ark" })).toEqual(["cloud-box", "gcp-ark"]);
    expect(computeSpilloverArgs("/srv/ark/parity/runs/abc123", 4)).toEqual([
      "compute", "run", "--need", "quiet,os=linux,ram=24g,cores=8", "--", "bun", "/srv/ark/parity/runs/abc123/box.js", "/srv/ark/parity/runs/abc123",
    ]);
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

describe("launch on the box (no flock queue)", () => {
  test("the run starts directly under systemd-run with 0s lease queue and releases CPU claims on stop", () => {
    const s = launchScript(plan);
    expect(s).toContain(`--unit=${unitOf("abc123")}`);
    expect(s).toContain("bun $d/box.js $d");
    expect(s).not.toContain("flock");
    expect(s).not.toContain("measure.lock");
    expect(s).not.toContain('"state": "queued"');
    expect(s).toContain('"state": "starting"');
    expect(s).toContain("'ExecStopPost=/bin/bash /srv/ark/parity/runs/abc123/down.sh'");
    expect(launchScript({ ...plan, keep: true })).not.toContain("ExecStopPost");
  });

  test("down removes only this run's testmaps and releases its CPU claims", () => {
    const d = downScript("abc123");
    expect(d).toContain(`index($1, "par-abc123-") == 1`);
    expect(d).toContain(CPU_CLAIMS_DIR);
    expect(d).toContain("'abc123'");
  });

  test("status lists active pinned CPUs and concurrent runs (no lease.json)", () => {
    const st = statusScript("abc123");
    expect(st).toContain("/srv/ark/parity/runs/$r/status.json");
    expect(st).not.toContain("lease.json");
    const out = `@@FILE cpus\n0 abc123 par-abc123-1a\n1 abc123 par-abc123-1b\n@@FILE run/abc123/active\n{"id":"abc123","state":"measuring","step":"300 s of world time","wave":1,"cases":["arkfix-defaults"],"testmaps":["par-abc123-1a","par-abc123-1b"],"owner":{"host":"pc","root":"C:/w"},"started":"","updated":"","summary":[]}\n@@FILE log/abc123\n[1s] a\n[2s] b\n@@END\n`;
    const s = parseStatus(out);
    expect(s.cpus).toEqual([
      { cpu: "0", run: "abc123", testmap: "par-abc123-1a" },
      { cpu: "1", run: "abc123", testmap: "par-abc123-1b" },
    ]);
    expect(s.runs).toHaveLength(1);
    expect(s.runs[0]).toMatchObject({ id: "abc123", active: "active", status: { state: "measuring" }, log: ["[1s] a", "[2s] b"] });
    expect(sections("@@FILE records/0-x.json\n{}\n@@END\n")).toEqual({ "records/0-x.json": "{}\n" });
  });

  test("a run ends with one PARITY line", () => {
    expect(finalLine("abc123", "done", { summary: ["PASS arkfix-defaults | CPU"], unexpected: [] })).toBe("PARITY abc123 DONE: PASS arkfix-defaults | CPU");
    expect(finalLine("abc123", "failed", null, "testmaps did not boot what this run asked for")).toBe("PARITY abc123 FAILED: testmaps did not boot what this run asked for");
  });
});

// A fake host: answers each step's bash the way the box does, tracking atomic CPU claims and
// recording concurrent wave overlap.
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

function fakeHost(
  bootedMaskB: string,
  calls: string[],
  opts: { measureDelayMs?: number; onMeasureOverlap?: (n: number) => void } = {},
): Exec {
  const claimed = new Map<string, string>(); // cpu -> testmap
  let measuringNow = 0;
  return async (cmd) => {
    calls.push(cmd);
    if (cmd.includes("pswpout")) {
      const pins = [...claimed.entries()].map(([c, tm]) => `PIN claim-${tm} ${c}`).join("\n");
      return `HOST 3.1 8 36000 9000 0 1.2\nCPU 0 0\nCPU 1 1\nCPU 2 2\nCPU 3 3\nCPU 4 0\nCPU 5 1\nCPU 6 2\nCPU 7 3\n${pins ? `${pins}\n` : ""}TESTMAP wd1\n`;
    }
    if (cmd.includes("set -o noclobber")) {
      const namesLine = /for name in ([^;]+);/.exec(cmd)?.[1] ?? "";
      const names = [...namesLine.matchAll(/'([^']+)'/g)].map((m) => m[1]!);
      const candLine = /for c in ([^;]+);/.exec(cmd)?.[1] ?? "";
      const cands = candLine.trim().split(/\s+/);
      const assigned: [string, string][] = [];
      for (const n of names) {
        const free = cands.find((c) => !claimed.has(c));
        if (!free) {
          for (const [, c] of assigned) claimed.delete(c);
          return `NOCPUS ${assigned.length}/${names.length}\n`;
        }
        claimed.set(free, n);
        assigned.push([n, free]);
      }
      return `${assigned.map(([n, c]) => `CLAIMED ${n} ${c}`).join("\n")}\n`;
    }
    if (cmd.includes("cpu-*.claim") && cmd.includes("rm -f") && !cmd.includes("noclobber")) {
      for (const [c, tm] of [...claimed.entries()]) {
        if (cmd.includes(tm)) claimed.delete(c);
      }
      return "";
    }
    if (cmd.includes("sha256sum /srv/ark/server")) {
      const n = (cmd.match(/sha256sum /g) ?? []).length;
      return `${Array(n).fill("c".repeat(64)).join("\n")}\n`;
    }
    if (cmd.includes('echo "BOOT')) {
      const names = [...cmd.matchAll(/echo "BOOT (\S+)/g)].map((m) => m[1]!);
      return names.map((n) => (n.endsWith("a") ? `BOOT ${n} ${"a".repeat(64)} ${"b".repeat(64)} 0 0` : `BOOT ${n} ${"a".repeat(64)} ${"b".repeat(64)} ${bootedMaskB} ${bootedMaskB}`)).join("\n");
    }
    if (cmd.includes("SETTLE")) {
      const labels = [...cmd.matchAll(/^settle ([A-Z]) /gm)].map((m) => m[1]!);
      return `HZ 100 BTIME 1000\n${labels.map((l) => `SETTLE ${l} 2000.0 500 100 4000000 3000000`).join("\n")}\n`;
    }
    if (cmd.includes("printf 'peek")) {
      const labels = [...cmd.matchAll(/echo "@@([A-Z])"/g)].map((m) => m[1]!);
      const peek = JSON.stringify({ kind: "peek", world_time: 990, candidates: [["d1", 1, 2, 3], ["d2", 4, 5, 6]] });
      return `${labels.map((l) => `@@${l}\n${peek}`).join("\n")}\n@@END\n`;
    }
    if (cmd.includes("snap start")) {
      measuringNow++;
      opts.onMeasureOverlap?.(measuringNow);
      if (opts.measureDelayMs) await new Promise((r) => setTimeout(r, opts.measureDelayMs));
      measuringNow--;
      const sides = [...cmd.matchAll(/^side ([A-Z]) \$P[A-Z] \S+ (\S+)/gm)].map((m) => ({ l: m[1]!, n: m[2]! }));
      const snaps = sides.flatMap((s) => {
        const cpu = [...claimed.entries()].find(([, tm]) => tm === s.n)?.[0] ?? "0";
        const routeTicks = s.l === "A" ? 1200 : 1100;
        return [
          `SNAP start ${s.l} 1.0 0 4000000 3000000 100000 ${cpu}`,
          `SNAP route ${s.l} 21.0 400 4000000 3000000 120000 ${cpu}`,
          `SNAP end ${s.l} 61.0 ${routeTicks} 4000000 3000000 200000 ${cpu}`,
        ];
      });
      const saves = sides.map((s) => `SAVE ${s.l} 100`);
      const body = sides.map((s) => `@@${s.l}\n${probeFile(30)}`).join("");
      return `HZ 100 PIDS ${sides.map((_, i) => i + 1).join(" ")}\n${snaps.join("\n")}\n${saves.join("\n")}\n${body}@@END\n`;
    }
    return "";
  };
}

const hooks = (): WaveHooks & { lines: string[] } => {
  const lines: string[] = [];
  return { lines, say: (m) => lines.push(m), status: () => {}, stopping: () => false };
};

describe("concurrent waves on the box", () => {
  test("groups shared baselines across non-adjacent cases and respects RAM slots without MAX_MAPS=3", () => {
    const a120 = { mask: "0", idle: 1 as const, reclaims: false };
    const a30 = { mask: "0", idle: 1 as const, tick: 30, reclaims: false };
    const b = { mask: "ff", idle: 1 as const, reclaims: false };
    const groups = groupByBaseline([
      { id: "stock-vs-stock", says: "", expect: "pass", code_hash: "h", a: a120, b: a120 },
      { id: "tick-vs-stock-30", says: "", expect: "pass", code_hash: "h", a: a30, b },
      { id: "arkfix-defaults", says: "", expect: "pass", code_hash: "h", a: a120, b },
    ]);
    expect(groups.map((g) => g.map((c) => c.id))).toEqual([
      ["stock-vs-stock", "arkfix-defaults"],
      ["tick-vs-stock-30"],
    ]);
    expect(ramSlots(8000)).toBe(0);
    expect(ramSlots(14745)).toBe(2);
    expect(ramSlots(35726)).toBe(6);
  });

  test("measures with per-process CPU-s, per-unit PSI and pinned CPUs, then tears down and releases CPU claims", async () => {
    const calls: string[] = [];
    const h = hooks();
    const r = await runPlan(plan, fakeHost("ff", calls), h);
    expect(r.unexpected).toEqual([]);
    expect(r.records).toHaveLength(1);
    expect(h.lines.some((l) => l.includes("boot A ") && l.includes("| B ") && !l.includes("no boot snapshot"))).toBe(true);
    expect(r.records[0]).toMatchObject({
      case: "arkfix-defaults",
      pass: true,
      hash_v: 2,
      code_hash: "h",
      host: { start: { load1: 3.1, testmaps: ["wd1"] } },
      resources: {
        a: { cpu_pct_empty: 20, cpu_pct_route: 20, cpu_s_empty: 4, cpu_s_route: 8, cpu_psi_some_pct_empty: 0.1, cpu_psi_some_pct_route: 0.2, cpu_pin: "0" },
        b: { cpu_pct_empty: 20, cpu_pct_route: 17.5, cpu_s_empty: 4, cpu_s_route: 7, cpu_psi_some_pct_empty: 0.1, cpu_psi_some_pct_route: 0.2, cpu_pin: "1" },
      },
    });
    expect(r.summary[0]).toMatch(/^PASS arkfix-defaults/);
    expect(Object.keys(r.files).sort()).toEqual(["w1-a", "w1-b"]);
    expect(calls.some((c) => c.includes("AllowedCPUs=0"))).toBe(true);
    expect(calls.some((c) => c.includes("AllowedCPUs=1"))).toBe(true);
    expect(calls.some((c) => c === "ark testmap down par-abc123-1a --purge; ark testmap down par-abc123-1b --purge")).toBe(true);
    expect(calls.at(-1)).toContain(CPU_CLAIMS_DIR);
  });

  test("multi-case run with different A baselines (arkfix-defaults + tick-vs-stock-30) executes BOTH waves concurrently on disjoint CPUs", async () => {
    const calls: string[] = [];
    let maxConcurrentWaves = 0;
    const twoCases: RunPlan = {
      ...plan,
      cases: [
        plan.cases[0]!,
        { id: "tick-vs-stock-30", says: "tick", expect: "pass", code_hash: "h2", a: { mask: "0", idle: 1, tick: 30, reclaims: false }, b: { mask: "ff", idle: 1, tick: 120, reclaims: false } },
      ],
    };
    const r = await runPlan(
      twoCases,
      fakeHost("ff", calls, { measureDelayMs: 40, onMeasureOverlap: (n) => (maxConcurrentWaves = Math.max(maxConcurrentWaves, n)) }),
      hooks(),
    );
    expect(maxConcurrentWaves).toBe(2);
    expect(r.records.map((x) => x.case)).toEqual(["arkfix-defaults", "tick-vs-stock-30"]);
    // All 4 testmaps pinned to 4 disjoint physical cores: 0, 1, 2, 3.
    const pins = [
      r.records[0]!.resources.a.cpu_pin,
      r.records[0]!.resources.b.cpu_pin,
      r.records[1]!.resources.a.cpu_pin,
      r.records[1]!.resources.b.cpu_pin,
    ];
    expect(new Set(pins).size).toBe(4);
    expect(pins).toEqual(["0", "1", "2", "3"]);
  });

  test("a wrong booted mask fails the run before anything is measured, tears down and releases CPUs", async () => {
    const calls: string[] = [];
    await expect(runPlan(plan, fakeHost("ffffffffffffffff", calls), hooks())).rejects.toThrow(/did not boot what this run asked for[\s\S]*ARKFIX_MASK ffffffffffffffff, asked ff/);
    expect(calls.some((c) => c.includes("snap start"))).toBe(false);
    expect(calls.some((c) => c.includes("ark testmap down par-abc123-1a --purge"))).toBe(true);
    expect(calls.at(-1)).toContain(CPU_CLAIMS_DIR);
  });

  test("a side with its own tick rate boots at it, pins its CPU after restart, and keeps it in the record", async () => {
    const calls: string[] = [];
    const ticked: RunPlan = { ...plan, cases: [{ ...plan.cases[0]!, id: "tick-vs-stock-30", a: { mask: "0", idle: 1, tick: 30, reclaims: false }, b: { mask: "ff", idle: 1, tick: 120, reclaims: false } }] };
    const r = await runPlan(ticked, fakeHost("ff", calls), hooks());
    const up = calls.find((c) => c.includes("ark testmap up par-abc123-1a"))!;
    expect(up).toContain("NetServerMaxTickRate=30");
    expect(up).toContain("NetServerMaxTickRate=120");
    // Pinning happens AFTER tickAtBoot's systemctl restart so AllowedCPUs applies to the restarted unit.
    expect(up.indexOf("NetServerMaxTickRate=30")).toBeLessThan(up.indexOf("AllowedCPUs=0"));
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
    const { launchState, newRunId } = await import("./run.ts");
    expect(launchState("[19:40:01] building arkfix + livemods (release) on the box\n", true)).toEqual({ state: "building", line: "[19:40:01] building arkfix + livemods (release) on the box" });
    expect(launchState("[19:40:01] building\n[19:41:40] LAUNCHED openark-parity-abc123 on ark\n", false)).toBe(null);
    expect(launchState("[19:40:01] building\n[19:41:40] LAUNCH FAILED: remote step failed (exit 1)\n", false)?.state).toBe("failed");
    expect(launchState("[19:40:01] building\n", false)).toEqual({ state: "failed", line: "LAUNCH FAILED: the launcher exited without launching ([19:40:01] building)" });
    expect(newRunId()).toMatch(/^[a-z0-9]{6}$/);
  });
});

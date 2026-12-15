// Stage 88 server profiling and sizing tools: frame naming, subsystem split, module table, parsers.
import { describe, expect, test } from "bun:test";
import { moduleTable, parseCoverage, parseFuncList } from "./coverage.ts";
import { asmLabels, breakdown, classify, fnTable, frameName, loadSyms, lookup, parseStacks } from "./profile-classify.ts";
import { libFrames, parseArgs, profileScript, sampleHz, sections, SAMPLE_CAP } from "./profile.ts";
import { formatLive, parseLive, passTable, slotTarget } from "./profile-live.ts";
import { areaOf, assignModules, moduleOf } from "./server-modules.ts";

const MAP = "2921310 4e0 FTimerManager::Tick\n29200f0 3e0 FTimerManager::InternalSetTimerForNextTick\n3e47730 17b0 physx::Bp::BroadPhaseSap::batchUpdateFewUpdates\n";

describe("frames", () => {
  const syms = loadSyms(MAP, "0000000002517120 000000000000001c T AActor::GetWorld() const@@UE4\n");
  test("exe frames name from the map and exports; others stay unnamed", () => {
    expect(frameName("exe:0x2921400", syms)).toBe("FTimerManager::Tick");
    expect(frameName("exe:0x2517130", syms)).toBe("AActor::GetWorld() const");
    expect(frameName("exe:0x2517200", syms)).toBe("?exe");
    expect(lookup(syms, 0x29200f0)?.name).toBe("FTimerManager::InternalSetTimerForNextTick");
  });
  test("the hot-loaded livemods copy reads as liblivemods.so", () => {
    const libs = { "arkfix-livemods-815183-1797246824-611172180.so+0xcf1d8": "livemods::parity_probe::Tracker::moved" };
    expect(frameName("arkfix-livemods-815183-1797246824-611172180.so+0xcf1d8", syms, libs)).toBe("liblivemods.so!livemods::parity_probe::Tracker::moved");
    expect(frameName("arkfix-livemods-815183-1797246824-611172180.so+0x1", syms, libs)).toBe("?liblivemods.so");
    expect(frameName("arkfix-livemods-1-2-3.so!livemods_tick_v2", syms)).toBe("liblivemods.so!livemods_tick_v2");
  });
  test("an asm stub's frames take its own ELF label, Rust frames keep addr2line's name", () => {
    const nm = "00000000000eb850 t _RNvYNtNtCs6dJFaLZZr4u_3std2fs4File13read_exact_at\n00000000000eb98c t arkfix_px_find_last_added\n00000000000eba39 t arkfix_px_find_last_changed\n00000000000ebd40 T _RNvCs1_6arkfix4next\n0000000000200000 B some_bss\n";
    const offs = new Map([["libarkfix.so+0xeb9b4", "0xeb9b4"], ["libarkfix.so+0xeba40", "0xeba40"], ["libarkfix.so+0xeb860", "0xeb860"], ["libarkfix.so+0xebd50", "0xebd50"]]);
    expect(asmLabels(nm, offs)).toEqual({ "libarkfix.so+0xeb9b4": "arkfix_px_find_last_added", "libarkfix.so+0xeba40": "arkfix_px_find_last_changed" });
  });
  test("libFrames groups our libraries' frames by file, the livemods copy under liblivemods.so", () => {
    const out = "3 libarkfix.so+0xc22c5;exe:0x2921310\n2 arkfix-livemods-9-8-7.so+0xa3fb1;libarkfix.so+0x7e53b\n";
    const m = libFrames(out);
    expect([...m.keys()].sort()).toEqual(["libarkfix.so", "liblivemods.so"]);
    expect([...m.get("liblivemods.so")!]).toEqual([["arkfix-livemods-9-8-7.so+0xa3fb1", "0xa3fb1"]]);
    expect(m.get("libarkfix.so")!.size).toBe(2);
  });
});

describe("subsystems", () => {
  test("innermost rule is the work, outermost owner rule is what it was for", () => {
    const s = classify(["physx::Bp::BroadPhaseSap::batchUpdateFewUpdates", "?exe", "libarkfix.so!arkfix::stasis_timers::timer_manager_tick", "UWorld::Tick"]);
    expect(s.work).toBe("physx");
    expect(s.owner).toBe("timers");
  });
  test("breakdown splits samples and scales them to CPU seconds", () => {
    const syms = loadSyms(MAP);
    const stacks = parseStacks("3 exe:0x3e47800;exe:0x2921400\n1 exe:0x2921400\n");
    const b = breakdown(stacks, syms, 2.0);
    expect(b.samples).toBe(4);
    const physx = b.work.find((r) => r.id === "physx")!;
    expect(physx.samples).toBe(3);
    expect(physx.cpu_s).toBeCloseTo(1.5, 5);
  });
  test("sampler rate keeps a full-core route under the cap", () => {
    expect(sampleHz(120) * 120).toBeLessThanOrEqual(SAMPLE_CAP);
    expect(sampleHz(1)).toBe(1000);
    expect(sampleHz(100_000)).toBe(50);
  });
  test("sections splits the script's labelled output", () => {
    expect(sections("x\n@@A\nrow\n@@ATXT\nhead\n@@ASTACKS\n1 exe:0x1\n@@END\n")).toEqual({ A: "row\n", ATXT: "head\n", ASTACKS: "1 exe:0x1\n" });
  });
  test("fnTable: inclusive, leaf, and the callees under a function", () => {
    const syms = loadSyms(MAP);
    const stacks = parseStacks("3 exe:0x3e47800;exe:0x2921400\n1 exe:0x5;exe:0x2921400\n2 exe:0x29200f0\n");
    const incl = fnTable(stacks, syms, 6, { mode: "incl" });
    expect(incl.find((r) => r.name === "FTimerManager::Tick")!.cpu_s).toBeCloseTo(4, 5);
    expect(fnTable(stacks, syms, 6, { mode: "self" })[0]!.name).toBe("physx::Bp::BroadPhaseSap::batchUpdateFewUpdates");
    // A frame the map cannot name keeps its address.
    expect(fnTable(stacks, syms, 6, { mode: "under", re: /FTimerManager::Tick$/, depth: 1 }).map((r) => [r.name, r.samples])).toEqual([["physx::Bp::BroadPhaseSap::batchUpdateFewUpdates", 3], ["exe:0x5", 1]]);
    // Which instruction of a function its self time sits on.
    expect(fnTable(stacks, syms, 6, { mode: "addr", re: /batchUpdateFewUpdates/ })).toEqual([{ name: "physx::Bp::BroadPhaseSap::batchUpdateFewUpdates+0xd0 (0x3e47800)", samples: 3, cpu_s: 3, share: 0.5 }]);
  });
  test("--phase empty samples the empty window, live-map style with --idle 0 and --tick", () => {
    const o = parseArgs(["--phase", "empty", "--idle", "0", "--tick", "120", "--empty", "90"]);
    expect([o.phase, o.idle, o.tick, o.empty]).toEqual(["empty", 0, 120, 90]);
    expect(parseArgs([])).toMatchObject({ phase: "route", idle: 1 });
    expect(parseArgs([]).tick).toBeUndefined();
    expect(() => parseArgs(["--phase", "boot"])).toThrow(/--phase/);
    expect(() => parseArgs(["--idle", "2"])).toThrow(/--idle/);
    const empty = profileScript(["n"], ["run x\n"], { empty: 90, route: 30, hz: 600, phase: "empty" });
    const route = profileScript(["n"], ["run x\n"], { empty: 90, route: 30, hz: 600 });
    // The sampler request rides on the probe's start for `empty`, on the route mark otherwise.
    expect(empty).toMatch(/"kind":"start"[^\n]*printf '%s %s\\n' 90 600 > \$3\/\.tick-profile\.req/);
    expect(empty).not.toMatch(/printf '%s %s\\n' 30 600/);
    expect(route).toMatch(/"phase":"route"[^\n]*\n\s*printf '%s %s\\n' 30 600/);
  });
});

describe("native server modules", () => {
  test("names map to modules, first rule wins", () => {
    expect(moduleOf("UNetDriver::TickFlush")?.id).toBe("net");
    expect(moduleOf("AShooterCharacter::ServerRequestUse_Implementation")?.id).toBe("rpc-impl");
    expect(moduleOf("FTimerManager::Tick")?.id).toBe("world");
    expect(moduleOf("physx::Bp::BroadPhaseSap::batchUpdateFewUpdates")?.id).toBe("physics");
    expect(moduleOf("no_such_function")).toBeUndefined();
  });
  test("address areas follow the server's link order", () => {
    expect(areaOf(0x81dc80)).toBe("startup");
    expect(areaOf(0xa83d90)).toBe("ark");
    expect(areaOf(0x1550000)).toBe("ark");
    expect(areaOf(0x2921310)).toBe("ue4");
    expect(areaOf(0x3e47730)).toBe("thirdparty");
  });
  test("unnamed functions take agreeing neighbours, else their area", () => {
    const starts = [0x2000000, 0x2000100, 0x2000200, 0x2000300, 0x2000400];
    const names = ["UNetDriver::TickFlush", undefined, "UNetConnection::Tick", undefined, "FTimerManager::Tick"];
    expect(assignModules(starts, names)).toEqual(["net", "net", "net", "ue4-other", "world"]);
  });
});

describe("coverage", () => {
  const text = "coverage funcs=3 bytes=96 patched=3 hit=2 hit_bytes=64 now_ms=9000 load_world_ms=4000 first_tick_ms=8000 trap_handler_replaced=0\n2000000 20 120\n2000100 20 8500\n";
  test("parses the report and the function list", () => {
    const c = parseCoverage(text);
    expect(c.header).toMatchObject({ funcs: 3, hit: 2, first_tick_ms: 8000 });
    expect([...c.hits]).toEqual([[0x2000000, 120], [0x2000100, 8500]]);
    expect(parseFuncList("2000000 20\n2000100 20\n2000200 20\n")).toEqual([{ start: 0x2000000, size: 0x20 }, { start: 0x2000100, size: 0x20 }, { start: 0x2000200, size: 0x20 }]);
  });
  test("module table counts boot, play-only and never-ran functions", () => {
    const funcs = parseFuncList("2000000 20\n2000100 20\n2000200 20\n");
    const boot = new Map([[0x2000000, 120]]);
    const all = new Map([[0x2000000, 120], [0x2000100, 8500]]);
    const rows = moduleTable(funcs, ["UNetDriver::TickFlush", undefined, "UNetConnection::Tick"], boot, all);
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({ id: "net", funcs: 3, boot: 1, play: 1, ran: 2 });
  });
});

describe("profile live", () => {
  // Box output shape: two map servers over 20 s, the host's swap layout, two journal passes (one
  // logged by Stage 88 arkfix with its kernel time, one older line estimated from wall time).
  const out = [
    "HZ 100 NPROC 8",
    "PROC 4100 ark-map@Gen2.service 3031040",
    "PROC 4200 ark-map@TheIsland.service 1268736",
    "BOX a 1000.0",
    "VM a zswpout 1000",
    "VM a zswpin 500",
    "VM a allocstall_movable 7",
    "THR a 4100 4100 5000 300 ShooterGameServ",
    "THR a 4100 4111 10 900 arkfix-cold-rec",
    "THR a 4200 4200 7000 100 ShooterGameServ",
    "BOX b 1020.0",
    "VM b zswpout 6120",
    "VM b zswpin 3060",
    "VM b allocstall_movable 7",
    "THR b 4100 4100 5100 320 ShooterGameServ",
    "THR b 4100 4111 10 1080 arkfix-cold-rec",
    "THR b 4100 4120 2 2 PoolThread_3",
    "THR b 4200 4200 7300 110 ShooterGameServ",
    "SWAP /swapfile 8388600 8388600 -2",
    "SWAP /swapfile-ark 25165816 25143296 -3",
    "SWAP /dev/nvme0n1p3 16777212 0 -4",
    "MEM MemTotal: 65524896",
    "MEM Zswap: 5383372",
    "MEM Zswapped: 24723584",
    "PASS ark-map@Gen2.service 1797250000 arkfix: ram/cold rss-drift reclaim (observe 8 s, clients=0): rss 2960.1->675.3 MB paged_out=2048.0 MB hot_dirty=1.0 MB hot_ws_kept=2.0 MB already_swapped=3.0 MB (16384 madvise calls, 0 errs=0, swap_stopped=false, 31234 ms, kernel 12.0 s = 5.9 ms/MB)",
    "PASS ark-map@Gen2.service 1797251200 arkfix: ram/cold post-boot reclaim (observe 15 s, clients=0): rss 2716.0->465.0 MB paged_out=2560.0 MB hot_dirty=1.0 MB hot_ws_kept=0.0 MB already_swapped=0.0 MB (43359 madvise calls, 0 errs=0, swap_stopped=false, 36000 ms)",
  ].join("\n");

  test("per-map user and kernel CPU, the cold-reclaim thread, top threads", () => {
    const l = parseLive(out);
    expect(l.window_s).toBe(20);
    const gen2 = l.maps.find((m) => m.map === "Gen2")!;
    // 102 user ticks and 202 kernel ticks (20 + 180 cold + 2 pool) over 20 s at HZ 100.
    expect(gen2).toMatchObject({ rss_mb: 2960, user_pct: 5.1, kernel_pct: 10.1, cold_pct: 9 });
    expect(gen2.top[0]).toEqual({ name: "arkfix-cold-rec", pct: 9 });
    expect(l.maps.find((m) => m.map === "TheIsland")).toMatchObject({ user_pct: 15, kernel_pct: 0.5, cold_pct: 0 });
    expect(l.vm).toMatchObject({ zswpout: 5120, zswpin: 2560, allocstall_movable: 0 });
  });

  test("slot target and the edge", () => {
    const l = parseLive(out);
    expect(slotTarget(l.swaps)).toEqual({ name: "/swapfile-ark", prio: -3, free_mb: 21 });
    expect(formatLive(l, { secs: 20, hours: 12 })).toContain("AT THE EDGE");
    expect(slotTarget(l.swaps.map((d) => ({ ...d, used_kb: d.size_kb })))).toBeNull();
  });

  test("reclaim passes: logged kernel time, or wall time minus paced sleeps", () => {
    const [drift, boot] = parseLive(out).passes;
    expect(drift).toMatchObject({ map: "Gen2", reason: "rss-drift", out_mb: 2048, kernel_s: 12, logged: true });
    expect(boot!.logged).toBe(false);
    // 2,560 MB in 256 KB batches = 10,240 sleeps of ~1.06 ms out of 36 s of wall time.
    expect(boot!.kernel_s).toBeCloseTo(36 - 10240 * 0.00106, 6);
    const rows = passTable(parseLive(out).passes, 12);
    expect(rows.map((r) => r.key)).toEqual(["Gen2 post-boot", "Gen2 rss-drift", "all maps"]);
    expect(rows.at(-1)).toMatchObject({ passes: 2, estimated: true });
    expect(rows.at(-1)!.gb).toBeCloseTo(4.5, 6);
  });
});

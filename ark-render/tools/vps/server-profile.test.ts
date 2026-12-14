// Stage 88 server profiling and sizing tools: frame naming, subsystem split, module table, parsers.
import { describe, expect, test } from "bun:test";
import { moduleTable, parseCoverage, parseFuncList } from "./coverage.ts";
import { breakdown, classify, frameName, loadSyms, lookup, parseStacks } from "./profile-classify.ts";
import { libFrames, sampleHz, sections, SAMPLE_CAP } from "./profile.ts";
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

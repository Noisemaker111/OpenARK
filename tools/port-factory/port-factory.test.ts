// Unit tests for Stage 88.7 100x Batched Porting Factory (`tools/port-factory/`):
// - Call-graph topological layering (Level 0 pure leaves -> Level 1 -> Level 2 -> ...)
// - Tarjan SCC cycle condensation & cycle breaking
// - Reflection-gen & client-ui filtering
// - Disjoint 50-100 function batch partitioning with zero shared files
// - Flat-snapshot (`this <= 64 KiB`, no global mutation) vs subsystem-replayable classification
// - Coverage census parsing & live-host safety guard
// - Multi-function sweep-spec generation, OADIFF01/OASWEEP1 binary codec, & replay aggregation
import { describe, expect, test } from "bun:test";
import {
  assertSafeCoverageHost,
  buildRemoteCoveragePlan,
  categorizeModule,
  classifyWinFuncModule,
  parseBootCoverageEvidence,
  parsePdbModulesTxt,
} from "./coverage.ts";
import {
  classifyReplayability,
  computeLeafFirstLayers,
  decodeMsvcSignature,
  MAX_FLAT_THIS_BYTES,
  partitionIntoDisjointBatches,
  tarjanScc,
  verifyDisjointBatches,
  type CallGraphNode,
} from "./plan.ts";
import {
  aggregateBatchResults,
  decodeOadiff01,
  decodeSweepBundle,
  encodeOadiff01,
  encodeSweepBundle,
  generateSweepSpec,
  generateSyntheticBatchWorkspace,
  nameOffsetInLayout,
  type RecordedCall,
  type RecordingHeader,
} from "./sweep.ts";
import { cleanSymbolName, extractClassName } from "./winidx.ts";
import { resolveVpsIp } from "../../ark-render/tools/lib/env.ts";

function makeNode(
  id: number,
  name: string,
  opts: {
    callees?: number[];
    allCalleeNames?: string[];
    subsystem?: string;
    thisSizeWin?: number | null;
    thisSizeLinux?: number | null;
    winSize?: number;
    linuxAddr?: number | null;
    mangled?: string;
  } = {},
): CallGraphNode {
  const subsystem = opts.subsystem ?? "game-dino";
  return {
    id,
    mangled: opts.mangled ?? `?${name.split("::").pop() ?? name}@${name.split("::")[0] ?? ""}@@QEAANXZ`,
    demangled: name,
    cleanName: name,
    winRva: 0x10000 + id * 0x40,
    winSize: opts.winSize ?? 128,
    linuxAddr: opts.linuxAddr !== undefined ? opts.linuxAddr : 0xa00000 + id * 0x40,
    linuxSize: 128,
    className: extractClassName(name),
    subsystem,
    category: categorizeModule(subsystem),
    callees: opts.callees ?? [],
    callersCount: 1,
    isVirtual: false,
    thisSizeWin: opts.thisSizeWin !== undefined ? opts.thisSizeWin : 1024,
    thisSizeLinux: opts.thisSizeLinux !== undefined ? opts.thisSizeLinux : 1024,
    allCalleeNames: opts.allCalleeNames ?? [],
  };
}

describe("winidx symbol helpers", () => {
  test("cleanSymbolName & extractClassName normalize MSVC and Linux names", () => {
    expect(cleanSymbolName("public: virtual double __cdecl AShooterGameState::GetNetworkTimeDelta(double, bool) const")).toBe(
      "AShooterGameState::GetNetworkTimeDelta",
    );
    expect(extractClassName("APrimalDinoCharacter::IsBossDino")).toBe("APrimalDinoCharacter");
    expect(extractClassName("TArray<int>::Add")).toBe("TArray");
    expect(extractClassName("FreeHelperFunc")).toBeNull();
  });

  test("decodeMsvcSignature decodes common MSVC return types", () => {
    expect(decodeMsvcSignature("?GetNetworkTimeDelta@AShooterGameState@@QEAANN_N@Z", "AShooterGameState::GetNetworkTimeDelta").retKind).toBe("f64");
    expect(decodeMsvcSignature("?IsBossDino@APrimalDinoCharacter@@QEBA_NXZ", "APrimalDinoCharacter::IsBossDino").retKind).toBe("u8");
    expect(decodeMsvcSignature("?GetHealth@APrimalCharacter@@QEAAMXZ", "APrimalCharacter::GetHealth").retKind).toBe("f32");
    expect(decodeMsvcSignature("?Tick@AActor@@UEAAXM@Z", "AActor::Tick").retKind).toBe("void");
    expect(decodeMsvcSignature("?GetLevel@APrimalDinoCharacter@@QEAAHXZ", "APrimalDinoCharacter::GetLevel").retKind).toBe("u32");
    expect(
      decodeMsvcSignature(
        "??$Cast@VAShooterPlayerController@@@@YAPEAVAShooterPlayerController@@PEAVUObject@@@Z",
        "Cast<AShooterPlayerController>",
      ).retKind,
    ).toBe("u64");
  });
});

describe("call-graph SCC condensation & leaf-first layering", () => {
  test("DAG layers pure leaves at Level 0 and callers strictly above callees", () => {
    // 0 (leaf), 1 (leaf), 2 -> 0, 3 -> {1, 2}, 4 -> 3
    const nodes = [
      makeNode(0, "APrimalDinoCharacter::GetBaseHealth"),
      makeNode(1, "APrimalDinoCharacter::GetScale"),
      makeNode(2, "APrimalDinoCharacter::GetMaxHealth", { callees: [0] }),
      makeNode(3, "APrimalDinoCharacter::ComputeScaledHealth", { callees: [1, 2] }),
      makeNode(4, "APrimalDinoCharacter::RefreshStats", { callees: [3] }),
    ];
    const res = computeLeafFirstLayers(nodes);
    const lvl = new Map(res.layered.map((n) => [n.id, n.level]));
    expect(lvl.get(0)).toBe(0);
    expect(lvl.get(1)).toBe(0);
    expect(lvl.get(2)).toBe(1);
    expect(lvl.get(3)).toBe(2);
    expect(lvl.get(4)).toBe(3);
    expect(res.cyclicSccs).toBe(0);
    expect(res.nodesInCycles).toBe(0);
  });

  test("Tarjan SCC breaks mutual recursion cycles cleanly and elevates cyclic SCCs above Level 0", () => {
    // 0 (pure leaf) <- 1 <-> 2 (cycle) <- 3 (caller of cycle)
    // Plus standalone cycle 4 <-> 5 with no external callees (must be Level 1, not pure leaf Level 0)
    const nodes = [
      makeNode(0, "APrimalBuff::GetDuration"),
      makeNode(1, "APrimalBuff::StepA", { callees: [0, 2] }),
      makeNode(2, "APrimalBuff::StepB", { callees: [1] }),
      makeNode(3, "APrimalBuff::Update", { callees: [1] }),
      makeNode(4, "APrimalBuff::Ping", { callees: [5] }),
      makeNode(5, "APrimalBuff::Pong", { callees: [4] }),
    ];
    const res = computeLeafFirstLayers(nodes);
    const byId = new Map(res.layered.map((n) => [n.id, n]));

    expect(res.cyclicSccs).toBe(2);
    expect(res.nodesInCycles).toBe(4);
    expect(byId.get(0)!.level).toBe(0);
    expect(byId.get(0)!.inCycle).toBe(false);

    // Cycle {1, 2} shares one SCC at Level 1 (above leaf 0)
    expect(byId.get(1)!.sccId).toBe(byId.get(2)!.sccId);
    expect(byId.get(1)!.inCycle).toBe(true);
    expect(byId.get(1)!.level).toBe(1);
    expect(byId.get(2)!.level).toBe(1);
    expect(byId.get(3)!.level).toBe(2);

    // Standalone cycle {4, 5} is in a cycle -> Level 1 (never marked Level 0 pure leaf)
    expect(byId.get(4)!.sccId).toBe(byId.get(5)!.sccId);
    expect(byId.get(4)!.inCycle).toBe(true);
    expect(byId.get(4)!.level).toBe(1);
    expect(byId.get(4)!.replayClass).toBe("subsystem-replayable");
  });

  test("iterative tarjanScc handles deep 2,000-node chains without stack overflow", () => {
    const ids = Array.from({ length: 2000 }, (_, i) => i);
    const adj = new Map<number, number[]>();
    for (let i = 0; i < 1999; i++) adj.set(i, [i + 1]);
    adj.set(1999, []);
    const { sccs } = tarjanScc(ids, adj);
    expect(sccs.length).toBe(2000);
  });
});

describe("flat-snapshot vs subsystem-replayable classification", () => {
  test("classifies small leaf with no global mutation as flat-snapshot", () => {
    const n = makeNode(0, "AShooterGameState::GetNetworkTimeDelta", {
      subsystem: "game-world",
      thisSizeLinux: 0xb88,
      allCalleeNames: ["FMath::Max"],
    });
    const r = classifyReplayability(n, 0, false);
    expect(r.replayClass).toBe("flat-snapshot");
  });

  test("rejects >64 KB this, global mutator calls, cycles, and deep call depth", () => {
    const bigThis = makeNode(1, "ABigActor::Compute", { thisSizeLinux: MAX_FLAT_THIS_BYTES + 8 });
    expect(classifyReplayability(bigThis, 0, false).replayClass).toBe("subsystem-replayable");

    const mutGlobal = makeNode(2, "APrimalDinoCharacter::SpawnBaby", { allCalleeNames: ["UWorld::SpawnActor"] });
    const rMut = classifyReplayability(mutGlobal, 0, false);
    expect(rMut.replayClass).toBe("subsystem-replayable");
    expect(rMut.replayReasons.some((x) => x.includes("calls_global_mutator"))).toBe(true);

    const deep = makeNode(3, "APrimalDinoCharacter::ComplexTick");
    expect(classifyReplayability(deep, 4, false).replayClass).toBe("subsystem-replayable");

    const cyc = makeNode(4, "APrimalDinoCharacter::Recurse");
    expect(classifyReplayability(cyc, 1, true).replayClass).toBe("subsystem-replayable");
  });
});

describe("disjoint 50-100 function batch partitioning", () => {
  test("partitions 320 functions across classes/subsystems into disjoint 50-100 fn packets with zero shared files", () => {
    const nodes: CallGraphNode[] = [];
    let id = 0;
    // 140 methods on one giant class (must shard cleanly with disjoint files)
    for (let i = 0; i < 140; i++) {
      nodes.push(makeNode(id++, `APrimalDinoCharacter::LeafMethod_${i}`, { subsystem: "game-dino" }));
    }
    // 90 methods across 3 classes in game-items (Level 0)
    for (let c = 0; c < 3; c++) {
      for (let i = 0; i < 30; i++) {
        nodes.push(makeNode(id++, `UPrimalItemType${c}::GetStat_${i}`, { subsystem: "game-items" }));
      }
    }
    // 90 Level-1 methods in game-dino calling Level-0 methods
    for (let i = 0; i < 90; i++) {
      nodes.push(makeNode(id++, `APrimalDinoCharacter::ComposeMethod_${i}`, { subsystem: "game-dino", callees: [i % 140] }));
    }

    const { layered } = computeLeafFirstLayers(nodes);
    const batches = partitionIntoDisjointBatches(layered, { minBatch: 50, maxBatch: 100 });

    const totalAssigned = batches.reduce((s, b) => s + b.counts.total, 0);
    expect(totalAssigned).toBe(320);

    // Every batch is within [50, 100]
    for (const b of batches) {
      expect(b.counts.total).toBeGreaterThanOrEqual(50);
      expect(b.counts.total).toBeLessThanOrEqual(100);
    }

    // Zero shared files across all batches
    const disjoint = verifyDisjointBatches(batches);
    expect(disjoint.ok).toBe(true);
    expect(disjoint.sharedFiles).toEqual([]);

    // Deliberately duplicating a file across two batches must fail verifyDisjointBatches
    if (batches.length >= 2) {
      const broken = batches.map((b, i) =>
        i === 1 ? { ...b, owned_files: [...b.owned_files, batches[0]!.owned_files[0]!] } : b,
      );
      const badCheck = verifyDisjointBatches(broken);
      expect(badCheck.ok).toBe(false);
      expect(badCheck.sharedFiles.length).toBe(1);
    }

    // Leaf-first wave ordering: Level-0 batches are Wave 0, Level-1 batch depending on them has Wave >= 1
    const l0Batches = batches.filter((b) => b.level_max === 0);
    const l1Batches = batches.filter((b) => b.level_min >= 1);
    expect(l0Batches.length).toBeGreaterThan(0);
    expect(l1Batches.length).toBeGreaterThan(0);
    for (const b of l0Batches) expect(b.wave).toBe(0);
    for (const b of l1Batches) {
      expect(b.wave).toBeGreaterThanOrEqual(1);
      expect(b.depends_on_batches.length).toBeGreaterThan(0);
    }
  });
});

describe("coverage analyzer & live-host safety guard", () => {
  test("assertSafeCoverageHost blocks the live game host and allows an off-box host", () => {
    expect(() => assertSafeCoverageHost("ark")).toThrow(/forbidden/);
    expect(() => assertSafeCoverageHost(`ark@${resolveVpsIp()}`)).toThrow(/forbidden/);
    expect(() => assertSafeCoverageHost(resolveVpsIp())).toThrow(/forbidden/);
    expect(() => assertSafeCoverageHost("play.ark.noisemakerjon.com")).toThrow(/forbidden/);
    expect(() => assertSafeCoverageHost("")).toThrow(/requires --host/);
    expect(() => assertSafeCoverageHost("ark@198.51.100.253")).not.toThrow();
    const plan = buildRemoteCoveragePlan({ host: "ark@198.51.100.253", map: "TheIsland", emptySecs: 15, routeSecs: 45 });
    expect(plan.runScript).toContain("--arkfix-mask 0");
    expect(plan.runScript).toContain("coverage.req");
    expect(plan.runScript).toContain("parity.req");
    expect(plan.runScript).not.toContain("pipefail");
  });

  test("parsePdbModulesTxt and parseBootCoverageEvidence parse real formats", () => {
    const mods = parsePdbModulesTxt(
      [
        "every function in the PDB by native-server module (22 rules):",
        "  reflection-gen     64382   18617 KiB  generated reflection glue [ShooterGame 31691]",
        "  game-dino           1206    1511 KiB  ARK dinos [ShooterGame 1206]",
        "  client-ui          20162    8837 KiB  HUD, UI, rendering [Engine 5066]",
      ].join("\n"),
    );
    expect(mods.length).toBe(3);
    expect(mods[0]!.category).toBe("reflection_gen");
    expect(mods[1]!.category).toBe("ark_game");
    expect(mods[2]!.category).toBe("client_ui");
    expect(classifyWinFuncModule("APrimalDinoCharacter::IsBossDino", "")).toBe("game-dino");
    expect(classifyWinFuncModule("Z_Construct_UClass_AActor", "")).toBe("reflection-gen");

    const bootText = "coverage funcs=190120 bytes=58161207 patched=190009 hit=55725 hit_bytes=18925777 now_ms=161454 load_world_ms=97884 first_tick_ms=161057\n900100 40 120\n";
    const playText = "coverage funcs=190120 bytes=58161207 patched=190009 hit=61000 hit_bytes=20500000 now_ms=300000 load_world_ms=97884 first_tick_ms=161057\n900100 40 120\n900200 80 250000\n";
    const parsed = parseBootCoverageEvidence({ bootDumpText: bootText, playDumpText: playText });
    expect(parsed.summary!.boot_hit_funcs).toBe(55725);
    expect(parsed.summary!.play_status).toBe("measured");
    expect(parsed.summary!.play_delta_funcs).toBe(5275);
    expect(parsed.bootHits.has(0x900100)).toBe(true);
    expect(parsed.playHits.has(0x900200)).toBe(true);
  });
});

describe("multi-function sweep spec, binary codec, and replay aggregation", () => {
  test("OADIFF01 and OASWEEP1 binary recordings round-trip byte-for-byte", () => {
    const hdr: RecordingHeader = { addr: 0xedd620n, thisLen: 16, retTag: 6 };
    const call: RecordedCall = {
      regs: [0x1000n, 1n, 2n, 3n, 4n, 5n],
      xmm: [
        [0x4059000000000000n, 0n],
        [0n, 0n],
        [0n, 0n],
        [0n, 0n],
        [0n, 0n],
        [0n, 0n],
        [0n, 0n],
        [0n, 0n],
      ],
      stack: [0n, 0n, 0n, 0n, 0n, 0n, 0n, 0n],
      retRax: 0n,
      retRdx: 0n,
      retXmm0: 0x4020000000000000n,
      retXmm1: 0n,
      stockUs: 3n,
      thisBefore: new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]),
      thisAfter: new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 99]),
    };

    const rawSingle = encodeOadiff01(hdr, [call]);
    // 28B header + 284B call header + 2 * 16B this snapshots = 344 bytes (exact ark_contracts::difftest layout)
    expect(rawSingle.length).toBe(28 + 284 + 32);
    const decSingle = decodeOadiff01(rawSingle);
    expect(decSingle.header).toEqual(hdr);
    expect(decSingle.calls.length).toBe(1);
    expect(decSingle.calls[0]!.retXmm0).toBe(call.retXmm0);
    expect([...decSingle.calls[0]!.thisAfter]).toEqual([...call.thisAfter]);
    expect(() => decodeOadiff01(new Uint8Array([1, 2, 3]))).toThrow(/OADIFF01/);
    expect(() => decodeOadiff01(rawSingle.subarray(0, rawSingle.length - 4))).toThrow(/truncated/);

    const bundle = encodeSweepBundle([
      { symbol: "port_fn_a", header: hdr, calls: [call] },
      { symbol: "port_fn_b", header: { addr: 0xedd700n, thisLen: 0, retTag: 2 }, calls: [] },
    ]);
    const decBundle = decodeSweepBundle(bundle);
    expect(decBundle.length).toBe(2);
    expect(decBundle[0]!.symbol).toBe("port_fn_a");
    expect(decBundle[1]!.symbol).toBe("port_fn_b");
    expect(decBundle[1]!.header.retTag).toBe(2);
    expect(() => decodeSweepBundle(new Uint8Array([0, 0, 0]))).toThrow(/OASWEEP1/);
  });

  test("generateSweepSpec, generateSyntheticBatchWorkspace, and aggregateBatchResults work end-to-end", () => {
    const nodes = Array.from({ length: 60 }, (_, i) => makeNode(i, `APrimalBuff::Leaf_${i}`, { subsystem: "game-buffs" }));
    const { layered } = computeLeafFirstLayers(nodes);
    const [batch] = partitionIntoDisjointBatches(layered, { minBatch: 50, maxBatch: 100 });
    expect(batch).toBeDefined();

    const { spec, reqText } = generateSweepSpec(batch!, { calls: 10, every: 1, secs: 120 });
    expect(spec.total_functions).toBe(60);
    expect(reqText).toContain("sweep_id sweep-batch-001-game-buffs");
    expect(reqText.split("\n").filter((l) => l.startsWith("fn ")).length).toBe(60);

    const ws = generateSyntheticBatchWorkspace(batch!, { callsPerFunc: 5, injectFaults: 2 });
    const decoded = decodeSweepBundle(ws.sweepBytes);
    expect(decoded.length).toBe(60);
    expect(decoded[0]!.calls.length).toBe(5);
    expect(ws.portLibRs).toContain(batch!.functions[0]!.port_symbol);

    const report = aggregateBatchResults({
      batchId: batch!.batch_id,
      isolateMode: "direct",
      buildMs: 1200,
      replayMs: 1.5,
      functions: batch!.functions.map((f, idx) => ({
        symbol: f.port_symbol,
        demangled: f.demangled,
        calls: 20,
        same: idx === 0 ? 18 : 20,
        diff: idx === 0 ? 2 : 0,
        crash: 0,
        hang: 0,
        replay_us: 25,
        passed: idx !== 0,
        ...(idx === 0 ? { first_diff: "ret_diff" } : {}),
      })),
    });
    expect(report.total_functions).toBe(60);
    expect(report.passed_functions).toBe(59);
    expect(report.failed_functions).toBe(1);
    expect(report.calls_same).toBe(1198);
    expect(report.calls_diff).toBe(2);
    expect(report.all_passed).toBe(false);
    expect(report.functions_per_sec_replay).toBe(40000);
    expect(report.speedup_vs_single_live_boot).toBeGreaterThan(10000);

    expect(
      nameOffsetInLayout(
        {
          class_name: "AShooterGameState",
          win_size: 0xb88,
          linux_size: 0xb88,
          bases: [],
          win_fields: [],
          linux_fields: [
            { name: "NetworkTime", offset: 0x3b8 },
            { name: "DayNumber", offset: 0x3c8 },
          ],
        },
        0x3bc,
      ),
    ).toBe("NetworkTime+0x4");
  });
});

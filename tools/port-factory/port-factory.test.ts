import { describe, expect, test } from "bun:test";
import { buildCoverageCensus, summarizeParityJsonl } from "./coverage.ts";
import { parseLinuxMap, parseSdkIndex, parseWinIndex, resolveSdkClass } from "./pdb-index.ts";
import {
  buildPortPlan,
  computeSccAndLayers,
  decodeMsvcSignature,
  exclusionReason,
  MAX_FLAT_THIS_BYTES,
  splitClassAndMethod,
  type GraphFuncInput,
} from "./plan.ts";
import {
  aggregateBatchReport,
  decodeOadiff01,
  decodeSweepBundle,
  diffBytes,
  encodeOadiff01,
  encodeSweepBundle,
  generateSweepSpec,
  parseRunnerOutput,
  type RecordedCall,
  type SweepRecordingBundle,
} from "./sweep.ts";

function makeInput(partial: Partial<GraphFuncInput> & { id: number; demangled: string }): GraphFuncInput {
  const { className, methodName } = splitClassAndMethod(partial.demangled);
  return {
    mangled: partial.mangled ?? `?${methodName}@${className}@@UEBANXZ`,
    className: partial.className ?? className,
    methodName: partial.methodName ?? methodName,
    module: partial.module ?? "game-dino",
    winRva: partial.winRva ?? 0x100000 + partial.id * 0x40,
    winSize: partial.winSize ?? 0x40,
    linuxAddr: partial.linuxAddr !== undefined ? partial.linuxAddr : 0xa00000 + partial.id * 0x40,
    linuxSize: partial.linuxSize !== undefined ? partial.linuxSize : 0x40,
    thisSize: partial.thisSize ?? 0x800,
    executed: partial.executed ?? true,
    calleeIds: partial.calleeIds ?? [],
    externalCalleeNames: partial.externalCalleeNames ?? [],
    ...partial,
  };
}

describe("call-graph topological layering & Tarjan SCCs", () => {
  test("assigns exact leaf-first layers on chain and diamond DAGs", () => {
    // 0 -> 1 -> 2 -> 3 (3 is leaf)
    // 0 -> 2 (shortcut)
    const { sccLayer, sccs } = computeSccAndLayers(4, [[1, 2], [2], [3], []]);
    expect(sccs.length).toBe(4);
    expect(sccLayer[0]).toBe(0); // Tarjan emits leaf first (node 3)
    const layerByNode = (res: ReturnType<typeof computeSccAndLayers>, node: number) => res.sccLayer[res.sccOf[node]!]!;
    const res = computeSccAndLayers(4, [[1, 2], [2], [3], []]);
    expect(layerByNode(res, 3)).toBe(0);
    expect(layerByNode(res, 2)).toBe(1);
    expect(layerByNode(res, 1)).toBe(2);
    expect(layerByNode(res, 0)).toBe(3);
  });

  test("collapses mutual-recursion cycles into SCCs and layers callers above them", () => {
    // 0 (caller) -> 1 -> 2 -> 3 -> 1 (3-node cycle), and 2 -> 4 (leaf)
    const res = computeSccAndLayers(5, [[1], [2], [3, 4], [1], []]);
    const layerOf = (u: number) => res.sccLayer[res.sccOf[u]!]!;
    expect(res.sccs.length).toBe(3); // {4}, {1,2,3}, {0}
    expect(res.sccOf[1]).toBe(res.sccOf[2]);
    expect(res.sccOf[2]).toBe(res.sccOf[3]);
    expect(res.sccs[res.sccOf[1]!]!.length).toBe(3);
    expect(layerOf(4)).toBe(0);
    expect(layerOf(1)).toBe(1);
    expect(layerOf(2)).toBe(1);
    expect(layerOf(3)).toBe(1);
    expect(layerOf(0)).toBe(2);
  });

  test("handles deep 2,500-node chains iteratively without stack overflow", () => {
    const n = 2500;
    const adj: number[][] = Array.from({ length: n }, (_, i) => (i + 1 < n ? [i + 1] : []));
    const res = computeSccAndLayers(n, adj);
    expect(res.sccLayer[res.sccOf[n - 1]!]!).toBe(0);
    expect(res.sccLayer[res.sccOf[0]!]!).toBe(n - 1);
  });
});

describe("symbol filtering & MSVC signature decoding", () => {
  test("strips reflection glue, client-ui, thirdparty, and compiler thunks while keeping ARK game funcs", () => {
    expect(exclusionReason("Z_Construct_UClass_APrimalDinoCharacter", "?Z_Construct", "reflection-gen")).toBe("reflection-gen");
    expect(exclusionReason("AShooterHUD::DrawHUD", "?DrawHUD@AShooterHUD@@", "client-ui")).toBe("client-ui");
    expect(exclusionReason("APrimalCharacter::`scalar deleting destructor'", "??_GAPrimalCharacter@@", "game-character")).toBe("thunk");
    expect(exclusionReason("APrimalDinoCharacter::GetStaminaCost", "?GetStaminaCost@APrimalDinoCharacter@@UEBAMXZ", "game-dino")).toBeNull();
  });

  test("decodes MSVC mangled return types and splits class/method names", () => {
    expect(decodeMsvcSignature("?GetNetworkTimeDelta@AShooterGameState@@UEBANXZ", "AShooterGameState::GetNetworkTimeDelta").retKind).toBe("f64");
    expect(decodeMsvcSignature("?GetWeight@UPrimalItem@@UEBAMXZ", "UPrimalItem::GetWeight").retKind).toBe("f32");
    expect(decodeMsvcSignature("?IsTamed@APrimalDinoCharacter@@QEBA_NXZ", "APrimalDinoCharacter::IsTamed").retKind).toBe("u8");
    expect(decodeMsvcSignature("?ResetState@APrimalBuff@@UEAAXXZ", "APrimalBuff::ResetState").retKind).toBe("void");
    expect(splitClassAndMethod("TMap<FName,int>::Find")).toEqual({ className: "TMap", methodName: "Find" });
    expect(splitClassAndMethod("GlobalHelperFunc")).toEqual({ className: "<global>", methodName: "GlobalHelperFunc" });
  });
});

describe("disjoint leaf-first batch partitioning & replayability classification", () => {
  test("classifies flat-snapshot vs subsystem with transitive global-mutation propagation", () => {
    const inputs: GraphFuncInput[] = [
      makeInput({ id: 1, demangled: "ADino::PureLeaf", thisSize: 0x400, externalCalleeNames: ["FMath::Clamp"] }),
      makeInput({ id: 2, demangled: "ADino::CallsPureLeaf", thisSize: 0x400, calleeIds: [1] }),
      makeInput({ id: 3, demangled: "ADino::HugeThis", thisSize: MAX_FLAT_THIS_BYTES + 16 }),
      makeInput({ id: 4, demangled: "ADino::SpawnsActor", thisSize: 0x400, externalCalleeNames: ["UWorld::SpawnActor"] }),
      makeInput({ id: 5, demangled: "ADino::CallsSpawner", thisSize: 0x400, calleeIds: [4] }),
    ];
    const { allPlanned } = buildPortPlan({ inputs, batchMin: 2, batchMax: 5 });
    const byName = new Map(allPlanned.map((f) => [f.demangled, f]));

    expect(byName.get("ADino::PureLeaf")!.replay_mode).toBe("flat-snapshot");
    expect(byName.get("ADino::PureLeaf")!.layer).toBe(0);
    expect(byName.get("ADino::CallsPureLeaf")!.replay_mode).toBe("flat-snapshot");
    expect(byName.get("ADino::CallsPureLeaf")!.layer).toBe(1);
    expect(byName.get("ADino::HugeThis")!.replay_mode).toBe("subsystem");
    expect(byName.get("ADino::SpawnsActor")!.replay_mode).toBe("subsystem");
    expect(byName.get("ADino::CallsSpawner")!.replay_mode).toBe("subsystem");
    expect(byName.get("ADino::CallsSpawner")!.replay_reasons).toContain("transitive_global_mutation");
  });

  test("emits disjoint 50-100 batches with zero shared files even across giant classes and snake-case collisions", () => {
    const inputs: GraphFuncInput[] = [];
    let nextId = 1;
    // Giant class with 165 methods across L0 and L1 -> must shard into disjoint files
    for (let i = 0; i < 165; i++) {
      const id = nextId++;
      inputs.push(
        makeInput({
          id,
          demangled: `APrimalCharacter::Method_${String(i).padStart(3, "0")}`,
          module: "game-character",
          calleeIds: i >= 100 ? [id - 100] : [],
        }),
      );
    }
    // Two distinct classes whose snake_case collides (FHttpReq vs FHTTPReq) across enough methods to span batches
    for (let i = 0; i < 65; i++) {
      inputs.push(makeInput({ id: nextId++, demangled: `FHttpReq::Op_${i}`, module: "game-world" }));
    }
    for (let i = 0; i < 65; i++) {
      inputs.push(makeInput({ id: nextId++, demangled: `FHTTPReq::Op_${i}`, module: "game-world" }));
    }

    const { manifest, batches } = buildPortPlan({ inputs, batchMin: 50, batchMax: 100 });
    expect(manifest.summary.disjoint_files_verified).toBe(true);
    expect(manifest.summary.shared_files_count).toBe(0);
    expect(manifest.summary.planned_funcs).toBe(inputs.length);

    // Every file appears in strictly ONE batch and every batch respects max size 100
    const seenFiles = new Set<string>();
    let totalFuncs = 0;
    for (const b of batches) {
      expect(b.function_count).toBeGreaterThanOrEqual(50);
      expect(b.function_count).toBeLessThanOrEqual(100);
      totalFuncs += b.function_count;
      for (const f of b.owned_files) {
        expect(seenFiles.has(f)).toBe(false);
        seenFiles.add(f);
      }
    }
    expect(totalFuncs).toBe(inputs.length);
  });
});

describe("binary .winidx / .sdkidx / Linux map readers", () => {
  test("parses synthetic ARKWIN04 and ARKSDK01 buffers and resolves inherited class fields", () => {
    // Build minimal ARKWIN04 buffer with 2 funcs: func 0 calls func 1
    const enc = new TextEncoder();
    const parts: Uint8Array[] = [];
    const pushU32 = (v: number) => {
      const b = new Uint8Array(4);
      new DataView(b.buffer).setUint32(0, v, true);
      parts.push(b);
    };
    const pushU64 = (v: bigint) => {
      const b = new Uint8Array(8);
      new DataView(b.buffer).setBigUint64(0, v, true);
      parts.push(b);
    };
    const pushStr = (s: string) => {
      const e = enc.encode(s);
      pushU32(e.length);
      parts.push(e);
    };

    parts.push(enc.encode("ARKWIN04"));
    pushU32(4);
    parts.push(new Uint8Array(32)); // exe_hash + pdb_fp
    pushU64(0x140000000n);
    pushU64(0n); // funcs_end_off
    pushU64(0n); // vtables_off
    pushU32(2); // 2 funcs
    // Func 0: 1 callee (id 1)
    for (const v of [0x1000, 0x30, 0, 1, 0, 0, 0, 0, 0, 0]) pushU32(v);
    pushStr("?Caller@ADino@@QEAAXXZ");
    pushStr("ADino::Caller");
    // Func 1: 0 callees, 1 caller (id 0)
    for (const v of [0x1040, 0x20, 1, 0, 0, 1, 0, 0, 0, 0]) pushU32(v);
    pushStr("?Leaf@ADino@@QEBAHXZ");
    pushStr("ADino::Leaf");
    pushU32(1);
    pushU32(1); // callees = [1]
    pushU32(1);
    pushU32(0); // callers = [0]
    pushU32(0); // func_strings
    pushU32(0); // literals
    pushU32(0); // lit_xrefs
    pushU32(0); // consts
    pushU32(0); // field_buckets
    pushU32(0); // field_refs
    pushU32(0); // vtables
    pushU32(0); // vtable_slots

    const totalLen = parts.reduce((s, p) => s + p.length, 0);
    const winBuf = new Uint8Array(totalLen);
    let off = 0;
    for (const p of parts) {
      winBuf.set(p, off);
      off += p.length;
    }

    const win = parseWinIndex(winBuf);
    expect(win.funcs.length).toBe(2);
    expect(win.funcs[0]!.pretty).toBe("ADino::Caller");
    expect(win.callees[0]).toBe(1);

    // Build minimal ARKSDK01 buffer: Base (+0x0, field Health@+0x10), Derived inherits Base@+0x0 + Stamina@+0x20
    const sParts: Uint8Array[] = [];
    const sU32 = (v: number) => {
      const b = new Uint8Array(4);
      new DataView(b.buffer).setUint32(0, v, true);
      sParts.push(b);
    };
    const sU64 = (v: bigint) => {
      const b = new Uint8Array(8);
      new DataView(b.buffer).setBigUint64(0, v, true);
      sParts.push(b);
    };
    const sStr = (s: string) => {
      const e = enc.encode(s);
      sU32(e.length);
      sParts.push(e);
    };
    sParts.push(enc.encode("ARKSDK01"));
    sU32(1);
    sParts.push(new Uint8Array(16));
    const strs = ["ABase", "ADino", "Health", "Stamina", "float"];
    sU32(strs.length);
    for (const s of strs) sStr(s);
    sU32(2); // classes
    // ABase: size 0x20, 0 bases, 1 field[0..1]
    sU32(0); sU64(0x20n); sU32(0); sU32(0); sU32(0); sU32(1); sU32(0); sU32(0);
    // ADino: size 0x30, 1 base[0..1], 1 field[1..2]
    sU32(1); sU64(0x30n); sU32(0); sU32(1); sU32(1); sU32(1); sU32(0); sU32(0);
    sU32(1); // bases: offset 0, ABase (idx 0)
    sU32(0); sU32(0);
    sU32(2); // fields
    sU64(0x10n); sU64(4n); sU32(2); sU32(4); sParts.push(new Uint8Array([0, 0]));
    sU64(0x20n); sU64(4n); sU32(3); sU32(4); sParts.push(new Uint8Array([0, 0]));
    sU32(0); // virtuals

    const sBuf = new Uint8Array(sParts.reduce((s, p) => s + p.length, 0));
    let sOff = 0;
    for (const p of sParts) {
      sBuf.set(p, sOff);
      sOff += p.length;
    }

    const sdk = parseSdkIndex(sBuf);
    const resolved = resolveSdkClass(sdk, "ADino");
    expect(resolved?.size).toBe(0x30);
    expect(resolved?.fields.map((f) => `${f.owner}::${f.name}@0x${f.offset.toString(16)}`)).toEqual([
      "ABase::Health@0x10",
      "ADino::Stamina@0x20",
    ]);

    const lmap = parseLinuxMap("edd620 40 AShooterGameState::GetNetworkTimeDelta\n");
    expect(lmap.get("AShooterGameState::GetNetworkTimeDelta")?.addr).toBe(0xedd620);
  });
});

describe("multi-function OASWEEP1 codec, sweep spec & replay aggregation", () => {
  test("round-trips OADIFF01 and OASWEEP1 recordings and rejects truncated input", () => {
    const call: RecordedCall = {
      regs: [0x1000n, 1n, 2n, 3n, 4n, 5n],
      xmm: Array.from({ length: 8 }, () => [0x3ff0000000000000n, 0n] as [bigint, bigint]),
      stack: [10n, 20n, 30n, 40n, 50n, 60n, 70n, 80n],
      retRax: 0n,
      retRdx: 0n,
      retXmm0: 0x4057d6bb33333333n,
      retXmm1: 0n,
      stockUs: 3n,
      thisBefore: new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]),
      thisAfter: new Uint8Array([1, 2, 3, 4, 9, 6, 7, 8]),
    };
    const rawSingle = encodeOadiff01({ addr: 0xedd620n, thisLen: 8, ret: "f64" }, [call]);
    const decSingle = decodeOadiff01(rawSingle);
    expect(decSingle.header).toEqual({ addr: 0xedd620n, thisLen: 8, ret: "f64" });
    expect(decSingle.calls.length).toBe(1);
    expect(decSingle.calls[0]!.thisAfter[4]).toBe(9);

    const bundle: SweepRecordingBundle = {
      batchId: "batch-001-game-world",
      entries: [
        { symbol: "port_a__f1", demangled: "A::F1", header: { addr: 0xedd620n, thisLen: 8, ret: "f64" }, calls: [call] },
        { symbol: "port_a__f2", demangled: "A::F2", header: { addr: 0xedd700n, thisLen: 8, ret: "vec3" }, calls: [call] },
      ],
    };
    const rawBundle = encodeSweepBundle(bundle);
    const decBundle = decodeSweepBundle(rawBundle);
    expect(decBundle.batchId).toBe("batch-001-game-world");
    expect(decBundle.entries.length).toBe(2);
    expect(decBundle.entries[1]!.header.ret).toBe("vec3");
    expect(() => decodeSweepBundle(rawBundle.subarray(0, rawBundle.length - 10))).toThrow();
    expect(() => decodeOadiff01(new TextEncoder().encode("BADMAGIC"))).toThrow();
  });

  test("generates multi-function sweep spec and aggregates pass/fail/diff replay output with field names", () => {
    const inputs: GraphFuncInput[] = [
      makeInput({ id: 1, demangled: "AShooterGameState::GetNetworkTimeDelta", module: "game-world", linuxAddr: 0xedd620, thisSize: 0xb88 }),
      makeInput({ id: 2, demangled: "AShooterGameState::GetDayNumber", module: "game-world", linuxAddr: 0xedd700, thisSize: 0xb88 }),
      makeInput({ id: 3, demangled: "AShooterGameState::SpawnWorld", module: "game-world", linuxAddr: 0xedd800, thisSize: 0xb88, externalCalleeNames: ["UWorld::SpawnActor"] }),
    ];
    const { batches } = buildPortPlan({
      inputs,
      batchMin: 1,
      batchMax: 10,
      structLookup: (cls) =>
        cls === "AShooterGameState"
          ? {
              name: cls,
              size: 0xb88,
              bases: [],
              fields: [{ owner: "AShooterGameState", name: "NetworkTimeDelta", offset: 0x20, size: 8, tyName: "double" }],
            }
          : undefined,
    });
    const batch = batches[0]!;
    const spec = generateSweepSpec(batch, { callsPerFn: 20, secs: 120 });
    expect(spec.hooked_funcs).toBe(2); // SpawnWorld skipped (subsystem)
    expect(spec.skipped_funcs).toBe(1);
    expect(spec.request_text).toContain("format OASWEEP1");
    expect(spec.request_text).toContain("0xedd620");
    expect(spec.request_text).toContain("0xedd700");

    const symToFn = new Map(spec.hooks.map((h, i) => [h.symbol, batch.functions[i]!]));
    const s0 = spec.hooks[0]!.symbol;
    const s1 = spec.hooks[1]!.symbol;
    const stdout = [
      `FN\t${s0}\t20\t20\t0\t0\t0\t45\t`,
      `FN\t${s1}\t20\t19\t1\t0\t0\t55\tcall=3 off=0x24 stock=01000000 port=ff000000`,
      `TOTAL_US\t100`,
    ].join("\n");

    const parsed = parseRunnerOutput(stdout, batch, symToFn);
    const report = aggregateBatchReport({ batchId: batch.batch_id, results: parsed.results, buildMs: 1200, replayMs: parsed.totalReplayMs });
    expect(report.total_functions).toBe(2);
    expect(report.passed_functions).toBe(1);
    expect(report.failed_functions).toBe(1);
    expect(report.all_passed).toBe(false);
    expect(report.total_calls).toBe(40);
    expect(report.calls_same).toBe(39);
    expect(report.calls_diff).toBe(1);
    expect(report.functions[1]!.sample_diffs[0]!.this_diffs[0]!.fieldName).toBe("AShooterGameState::NetworkTimeDelta+0x4");

    const a = new Uint8Array(64);
    const b = new Uint8Array(64);
    b[0x20] = 0xaa;
    b[0x23] = 0xbb;
    const diffs = diffBytes(a, b, batch.struct_layouts["AShooterGameState"]!.fields);
    expect(diffs.length).toBe(1);
    expect(diffs[0]!.offset).toBe(0x20);
    expect(diffs[0]!.fieldName).toBe("AShooterGameState::NetworkTimeDelta");
  });
});

describe("play-coverage census aggregation", () => {
  test("splits boot vs route vs play_ops deltas and excludes reflection-gen/client-ui from ARK totals", () => {
    const exeTables = {
      funcs: ["a00000 100", "a00100 100", "a00200 100", "a00300 100", "a00400 100"].join("\n"),
      map: [
        "a00000 100 APrimalDinoCharacter::BeginPlay",
        "a00100 100 APrimalDinoCharacter::TickMove",
        "a00200 100 AShooterGameMode::SaveWorld",
        "a00300 100 Z_Construct_UClass_APrimalDinoCharacter",
        "a00400 100 APrimalDinoCharacter::NeverCalled",
      ].join("\n"),
      nm: "",
    };
    const bootText = "coverage funcs=5 bytes=1280 patched=5 hit=2 hit_bytes=512 now_ms=1000 load_world_ms=500 first_tick_ms=900\na00000 100 100\na00300 100 200\n";
    const routeText = `${bootText}a00100 100 1500\n`;
    const playText = `${routeText}a00200 100 2500\n`;

    const census = buildCoverageCensus({
      map: "TheIsland",
      exeTables,
      bootText,
      routeText,
      playText,
      scenario: { empty_secs: 15, route_secs: 90, respawn_secs: 20, rcon_ops: ["SaveWorld"] },
    });

    expect(census.totals.boot_hit).toBe(2);
    expect(census.totals.route_hit).toBe(3);
    expect(census.totals.play_hit).toBe(4);
    expect(census.totals.boot_to_play_delta).toBe(2);
    expect(census.totals.ark_game_linux_total).toBe(4); // excludes Z_Construct_UClass
    expect(census.totals.ark_game_linux_boot).toBe(1);
    expect(census.totals.ark_game_linux_route).toBe(2);
    expect(census.totals.ark_game_linux_play).toBe(3);
    expect(census.totals.ark_game_linux_play_pct).toBe(75);
    expect(census.play_delta_samples.route_named).toEqual(["APrimalDinoCharacter::TickMove"]);
    expect(census.play_delta_samples.play_ops_named).toEqual(["AShooterGameMode::SaveWorld"]);

    const routeSum = summarizeParityJsonl(
      '{"kind":"sample","phase":"empty","near_moving":0}\n{"kind":"sample","phase":"route","near_moving":12}\n{"kind":"sample","phase":"route","near_moving":18}\n',
    );
    expect(routeSum).toEqual({ rows: 2, nearMovingDinoS: 30 });
  });
});

// `bun tools/port-factory/plan.ts`: Call-graph analyzer & leaf-first topological batcher
// for Stage 88.7 (100x Batched Porting Factory).
//
// Reads `ShooterGameServer.pdb` call-graph + class layouts (via pdbscan `.winidx` + `.sdkidx`
// + `ShooterGameServer.map` + optional `openark-engine/map/server/index/types.tsv` and optional
// Ghidra decompile dir), strips reflection-gen / client-ui / thirdparty code, breaks cycles with
// iterative Tarjan SCC condensation, layers functions leaf-first (Level 0 pure leaves -> Level 1 -> ...),
// classifies flat-snapshot (`this <= 64 KiB`, no global mutation) vs subsystem-replayable, and emits
// disjoint 50-100 function batch packets with zero shared files to `target/port-factory/batches/`.
//
// Usage:
//   bun tools/port-factory/plan.ts [--limit 500] [--scope server|ark] [--min-batch 50] [--max-batch 100]
//                                  [--executed <coverage.txt>] [--decompile-dir <dir>]
//                                  [--out-dir <dir>] [--json]
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseCoverage } from "../../ark-render/tools/vps/coverage.ts";
import { ARK_GAME_MODULES, categorizeModule, classifyWinFuncModule } from "./coverage.ts";
import {
  cleanSymbolName,
  defaultLinuxTypesTsv,
  ensureServerIndices,
  extractClassName,
  loadLinuxMap,
  loadLinuxTypesTsv,
  loadSdkIndex,
  loadWinIndex,
  resolveSdkClassFields,
  type LinuxLayoutClass,
  type SdkFieldInfo,
  type SdkIndexData,
} from "./winidx.ts";

const REPO = fileURLToPath(new URL("../../", import.meta.url));

/** Maximum `*this` snapshot size supported by flat-snapshot replay (matches arkfix MAX_THIS = 64 KiB). */
export const MAX_FLAT_THIS_BYTES = 65536;
export const MAX_FLAT_FUNC_BYTES = 8192;

/** Callee name patterns that indicate global/engine-subsystem side effects or I/O. */
export const GLOBAL_MUTATION_CALLEE_RE =
  /\b(?:FMemory::|FMalloc|Malloc|Realloc|Free|operator new|operator delete|StaticConstructObject|StaticAllocateObject|StaticFindObject|SpawnActor|DestroyActor|CollectGarbage|IncrementalPurgeGarbage|GWorld|GEngine|GUObjectArray|GConfig|ProcessEvent|ProcessInternal|CallFunction|SendBunch|LowLevelSend|SaveWorld|LoadWorld|SaveToFile|LoadFromFile|LoadPackage|CreateFile|WriteFile|DeleteFile|FCriticalSection::Lock|FScopeLock|SetTimer|ClearTimer|RegisterComponent|UnregisterComponent|MarkPendingKill|Broadcast|FMsg::Logf|FDebug::|AssertFailed|UE_LOG|sendto|recvfrom)\b/;

/** Compiler-generated thunks/stubs that should not be ported as game logic. */
export const COMPILER_STUB_RE =
  /^(?:`(?:scalar|vector|vbase|eh|dynamic|RTTI|local)|\?\?_[EG]|__scrt_|__acrt_|__vcrt_|_RTC_|_Crt|__security_|__GSHandler|__C_specific_handler|__CxxFrameHandler)/;

/** Singleton/global manager classes whose methods inherently mutate global subsystem state. */
export const GLOBAL_MANAGER_CLASS_RE =
  /^(?:FMemory|FMalloc\w*|FUObjectArray|FTickTaskManager|FTickTaskLevel|UNetDriver|UIpNetDriver|FLinkerLoad|FAsyncPackage|FConfigCacheIni|FModuleManager|FTaskGraph\w*)$/;

export type RetKind = "void" | "u8" | "u32" | "u64" | "u128" | "f32" | "f64" | "vec3" | "unknown";
export type ReplayClass = "flat-snapshot" | "subsystem-replayable";

export interface CallGraphNode {
  id: number;
  mangled: string;
  demangled: string;
  cleanName: string;
  winRva: number;
  winSize: number;
  linuxAddr: number | null;
  linuxSize: number | null;
  className: string | null;
  subsystem: string;
  category: "ark_game" | "engine_server" | "reflection_gen" | "client_ui" | "thirdparty";
  callees: number[];
  callersCount: number;
  isVirtual: boolean;
  thisSizeWin: number | null;
  thisSizeLinux: number | null;
  allCalleeNames: string[];
}

export interface LayeredNode extends CallGraphNode {
  sccId: number;
  sccSize: number;
  inCycle: boolean;
  level: number;
  signature: string;
  retKind: RetKind;
  portSymbol: string;
  replayClass: ReplayClass;
  replayReasons: string[];
}

export interface StructLayoutSummary {
  class_name: string;
  win_size: number | null;
  linux_size: number | null;
  bases: string[];
  win_fields: { owner: string; name: string; offset: number; size: number; type: string; bitfield?: [number, number] }[];
  linux_fields: { name: string; offset: number }[];
}

export interface BatchFunctionSpec {
  mangled: string;
  demangled: string;
  port_symbol: string;
  win_rva: string;
  win_size: number;
  linux_addr: string | null;
  linux_size: number | null;
  signature: string;
  ret_kind: RetKind;
  class_name: string | null;
  subsystem: string;
  level: number;
  scc_id: number;
  scc_size: number;
  in_cycle: boolean;
  called_leaves: string[];
  callees_in_graph: string[];
  callers_count: number;
  struct_refs: string[];
  this_size_win: number | null;
  this_size_linux: number | null;
  replay_class: ReplayClass;
  replay_reasons: string[];
  file_owner: string;
  decompiled_source: string | null;
}

export interface BatchPacket {
  schema_version: 1;
  batch_id: string;
  subsystem: string;
  wave: number;
  level_min: number;
  level_max: number;
  crate_name: string;
  crate_dir: string;
  owned_files: string[];
  depends_on_batches: string[];
  counts: {
    total: number;
    flat_snapshot: number;
    subsystem_replayable: number;
    linux_mapped: number;
    level_0: number;
    level_1: number;
    level_2: number;
    level_3_plus: number;
    in_cycles: number;
  };
  struct_layouts: Record<string, StructLayoutSummary>;
  functions: BatchFunctionSpec[];
}

export interface PlanManifest {
  schema_version: 1;
  generated_at: string;
  source_winidx: string;
  source_sdkidx: string;
  source_linux_map: string | null;
  scope: "server" | "ark";
  limit: number | null;
  min_batch: number;
  max_batch: number;
  pdb_totals: {
    raw_funcs: number;
    stripped_reflection_gen: number;
    stripped_client_ui: number;
    stripped_thirdparty: number;
    stripped_compiler_stubs: number;
    portable_server_funcs: number;
    ark_game_funcs: number;
    selected_funcs: number;
  };
  graph_stats: {
    total_nodes: number;
    total_edges: number;
    scc_count: number;
    cyclic_sccs: number;
    nodes_in_cycles: number;
    max_level: number;
    level_counts: Record<string, number>;
    level_0_pure_leaves: number;
    level_0_to_2_total: number;
    level_0_to_2_flat_snapshot: number;
    flat_snapshot_total: number;
    subsystem_replayable_total: number;
    linux_mapped_total: number;
  };
  batch_stats: {
    total_batches: number;
    total_waves: number;
    min_size: number;
    max_size: number;
    median_size: number;
    shared_files_across_batches: number;
    disjoint_verified: boolean;
  };
  batches: {
    batch_id: string;
    file: string;
    subsystem: string;
    wave: number;
    level_min: number;
    level_max: number;
    total: number;
    flat_snapshot: number;
    linux_mapped: number;
    depends_on: string[];
  }[];
}

/** Make a valid, collision-resistant Rust C-ABI symbol identifier from a demangled function name. */
export function makePortSymbol(cleanName: string, winRva: number, used: Set<string>): string {
  const base =
    "port_" +
    cleanName
      .replace(/::/g, "__")
      .replace(/[^A-Za-z0-9_]+/g, "_")
      .replace(/_+/g, "_")
      .replace(/^_|_$/g, "")
      .toLowerCase()
      .slice(0, 88);
  if (!used.has(base)) {
    used.add(base);
    return base;
  }
  const disambig = `${base}_${winRva.toString(16)}`;
  used.add(disambig);
  return disambig;
}

/** Decode approximate return type (`RetKind`) and readable signature from an MSVC mangled symbol. */
export function decodeMsvcSignature(mangled: string, cleanName: string): { retKind: RetKind; signature: string } {
  // Constructors & destructors return void.
  if (mangled.startsWith("??0") || mangled.startsWith("??1")) {
    return { retKind: "void", signature: `void ${cleanName}(this, ...)` };
  }
  // Find the MSVC encoding marker after the function/class terminator (`@@@@` for templates, `@@` otherwise).
  const isTpl = mangled.startsWith("??$");
  const sep = isTpl ? mangled.indexOf("@@@@") : mangled.indexOf("@@");
  const tail = sep >= 0 ? mangled.slice(sep + (isTpl ? 4 : 2)) : "";
  if (!tail) return { retKind: "unknown", signature: `unknown ${cleanName}(...)` };
  const m = /^(?:[A-Z]{0,4}?(?:EA[A-D]|AA|BA|SA|YA|ZA))(.*)$/.exec(tail);
  const retCode = m?.[1] ?? tail;

  let retKind: RetKind = "unknown";
  let retLabel = "unknown";
  if (retCode.startsWith("X")) {
    retKind = "void";
    retLabel = "void";
  } else if (retCode.startsWith("_N") || retCode.startsWith("E") || retCode.startsWith("C") || retCode.startsWith("D")) {
    retKind = "u8";
    retLabel = retCode.startsWith("_N") ? "bool" : "uint8";
  } else if (retCode.startsWith("H") || retCode.startsWith("I") || retCode.startsWith("J") || retCode.startsWith("K") || retCode.startsWith("W4")) {
    retKind = "u32";
    retLabel = retCode.startsWith("W4") ? "enum32" : "int32";
  } else if (retCode.startsWith("_J") || retCode.startsWith("_K") || retCode.startsWith("PEA") || retCode.startsWith("QEA") || retCode.startsWith("AEA") || retCode.startsWith("BEA")) {
    retKind = "u64";
    retLabel = retCode.startsWith("P") || retCode.startsWith("Q") ? "ptr" : retCode.startsWith("A") || retCode.startsWith("B") ? "ref" : "int64";
  } else if (retCode.startsWith("M")) {
    retKind = "f32";
    retLabel = "float";
  } else if (retCode.startsWith("N")) {
    retKind = "f64";
    retLabel = "double";
  } else if (retCode.startsWith("?AUFVector@@") || retCode.startsWith("UFVector@@")) {
    retKind = "vec3";
    retLabel = "FVector";
  } else if (retCode.startsWith("?AU") || retCode.startsWith("?AV") || retCode.startsWith("U") || retCode.startsWith("V")) {
    retKind = "u128";
    retLabel = "struct";
  }

  const isMember = cleanName.includes("::") && !tail.startsWith("SA") && !tail.startsWith("YA");
  return { retKind, signature: `${retLabel} ${cleanName}(${isMember ? "this, ..." : "..."})` };
}

/**
 * Iterative Tarjan Strongly Connected Components over a directed graph `adj`.
 * Safe for 100k+ nodes (zero recursion stack overflow).
 * Returns SCCs in reverse topological order (sinks/leaves first).
 */
export function tarjanScc(nodeIds: number[], adj: Map<number, number[]>): { sccs: number[][]; nodeToScc: Map<number, number> } {
  let nextIndex = 0;
  const index = new Map<number, number>();
  const lowlink = new Map<number, number>();
  const onStack = new Set<number>();
  const tarjanStack: number[] = [];
  const sccs: number[][] = [];
  const nodeToScc = new Map<number, number>();

  interface Frame {
    v: number;
    neighbors: number[];
    edgeIdx: number;
  }

  for (const start of nodeIds) {
    if (index.has(start)) continue;
    const callStack: Frame[] = [{ v: start, neighbors: adj.get(start) ?? [], edgeIdx: 0 }];
    index.set(start, nextIndex);
    lowlink.set(start, nextIndex);
    nextIndex++;
    tarjanStack.push(start);
    onStack.add(start);

    while (callStack.length > 0) {
      const top = callStack[callStack.length - 1]!;
      if (top.edgeIdx < top.neighbors.length) {
        const w = top.neighbors[top.edgeIdx++]!;
        if (!index.has(w)) {
          index.set(w, nextIndex);
          lowlink.set(w, nextIndex);
          nextIndex++;
          tarjanStack.push(w);
          onStack.add(w);
          callStack.push({ v: w, neighbors: adj.get(w) ?? [], edgeIdx: 0 });
        } else if (onStack.has(w)) {
          const curLow = lowlink.get(top.v)!;
          const wIdx = index.get(w)!;
          if (wIdx < curLow) lowlink.set(top.v, wIdx);
        }
      } else {
        callStack.pop();
        if (callStack.length > 0) {
          const parent = callStack[callStack.length - 1]!;
          const pLow = lowlink.get(parent.v)!;
          const vLow = lowlink.get(top.v)!;
          if (vLow < pLow) lowlink.set(parent.v, vLow);
        }
        if (lowlink.get(top.v) === index.get(top.v)) {
          const sccId = sccs.length;
          const comp: number[] = [];
          while (true) {
            const member = tarjanStack.pop()!;
            onStack.delete(member);
            nodeToScc.set(member, sccId);
            comp.push(member);
            if (member === top.v) break;
          }
          sccs.push(comp);
        }
      }
    }
  }

  return { sccs, nodeToScc };
}

/**
 * Condense cycles via Tarjan SCCs and compute leaf-first topological levels.
 * - Level 0: strictly acyclic single-node pure leaves (0 outgoing calls within the filtered graph).
 * - Level 1: nodes/SCCs calling only Level 0 nodes (or a self-contained cycle with 0 external calls).
 * - Level k: 1 + max(level(dep_scc)) across all outgoing edges to distinct SCCs.
 */
export function computeLeafFirstLayers(nodes: CallGraphNode[]): {
  layered: LayeredNode[];
  sccCount: number;
  cyclicSccs: number;
  nodesInCycles: number;
  totalEdges: number;
} {
  const byId = new Map<number, CallGraphNode>();
  const nodeIds: number[] = [];
  for (const n of nodes) {
    byId.set(n.id, n);
    nodeIds.push(n.id);
  }
  const adj = new Map<number, number[]>();
  let totalEdges = 0;
  for (const n of nodes) {
    const filtered = n.callees.filter((c) => c !== n.id && byId.has(c));
    adj.set(n.id, filtered);
    totalEdges += filtered.length;
  }

  const { sccs, nodeToScc } = tarjanScc(nodeIds, adj);
  const sccDeps: Set<number>[] = Array.from({ length: sccs.length }, () => new Set<number>());
  for (const n of nodes) {
    const uScc = nodeToScc.get(n.id)!;
    for (const callee of adj.get(n.id) ?? []) {
      const vScc = nodeToScc.get(callee)!;
      if (uScc !== vScc) sccDeps[uScc]!.add(vScc);
    }
  }

  // Tarjan emits SCCs in reverse topological order: every dependency `vScc` has `vScc < uScc`.
  // Compute levels with memoization so order assumptions are never fragile.
  const sccLevel = new Int32Array(sccs.length).fill(-1);
  const getLevel = (s: number): number => {
    if (sccLevel[s]! >= 0) return sccLevel[s]!;
    const stack: { s: number; expanded: boolean }[] = [{ s, expanded: false }];
    while (stack.length > 0) {
      const top = stack[stack.length - 1]!;
      if (sccLevel[top.s]! >= 0) {
        stack.pop();
        continue;
      }
      if (!top.expanded) {
        top.expanded = true;
        for (const dep of sccDeps[top.s]!) {
          if (sccLevel[dep]! < 0) stack.push({ s: dep, expanded: false });
        }
      } else {
        stack.pop();
        let maxDep = -1;
        for (const dep of sccDeps[top.s]!) {
          const dl = sccLevel[dep]!;
          if (dl > maxDep) maxDep = dl;
        }
        const isCycle = sccs[top.s]!.length > 1;
        // Pure acyclic leaf with 0 outgoing deps -> Level 0; cyclic SCC with 0 external deps -> Level 1.
        sccLevel[top.s] = maxDep < 0 ? (isCycle ? 1 : 0) : maxDep + 1;
      }
    }
    return sccLevel[s]!;
  };

  let cyclicSccs = 0;
  let nodesInCycles = 0;
  for (let s = 0; s < sccs.length; s++) {
    getLevel(s);
    if (sccs[s]!.length > 1) {
      cyclicSccs++;
      nodesInCycles += sccs[s]!.length;
    }
  }

  const usedSymbols = new Set<string>();
  const layered: LayeredNode[] = nodes.map((n) => {
    const sccId = nodeToScc.get(n.id)!;
    const sccSize = sccs[sccId]!.length;
    const inCycle = sccSize > 1;
    const level = sccLevel[sccId]!;
    const { retKind, signature } = decodeMsvcSignature(n.mangled, n.cleanName);
    const portSymbol = makePortSymbol(n.cleanName, n.winRva, usedSymbols);
    const { replayClass, replayReasons } = classifyReplayability(n, level, inCycle);
    return {
      ...n,
      sccId,
      sccSize,
      inCycle,
      level,
      signature,
      retKind,
      portSymbol,
      replayClass,
      replayReasons,
    };
  });

  return { layered, sccCount: sccs.length, cyclicSccs, nodesInCycles, totalEdges };
}

/** Decide whether a function is `flat-snapshot` replayable (`this <= 64 KiB`, no global mutation) vs `subsystem-replayable`. */
export function classifyReplayability(
  node: CallGraphNode,
  level: number,
  inCycle: boolean,
): { replayClass: ReplayClass; replayReasons: string[] } {
  const reasons: string[] = [];
  const effectiveThis = node.thisSizeLinux ?? node.thisSizeWin ?? 0;
  if (effectiveThis > MAX_FLAT_THIS_BYTES) {
    reasons.push(`this_size_exceeds_64kb:${effectiveThis}`);
  }
  if (inCycle) {
    reasons.push("in_call_cycle");
  }
  if (level > 2) {
    reasons.push(`deep_call_depth:${level}`);
  }
  if (node.winSize > MAX_FLAT_FUNC_BYTES) {
    reasons.push(`large_function_body:${node.winSize}B`);
  }
  if (node.className && GLOBAL_MANAGER_CLASS_RE.test(node.className)) {
    reasons.push(`global_manager_class:${node.className}`);
  }
  for (const calleeName of node.allCalleeNames) {
    const hit = GLOBAL_MUTATION_CALLEE_RE.exec(calleeName);
    if (hit) {
      reasons.push(`calls_global_mutator:${calleeName}`);
      break;
    }
  }
  if (reasons.length === 0) {
    return { replayClass: "flat-snapshot", replayReasons: ["this<=64KB", "no_global_mutation", `level=${level}`] };
  }
  return { replayClass: "subsystem-replayable", replayReasons: reasons };
}

function slugify(s: string): string {
  return (
    s
      .replace(/[^A-Za-z0-9]+/g, "_")
      .replace(/_+/g, "_")
      .replace(/^_|_$/g, "")
      .toLowerCase()
      .slice(0, 48) || "free_funcs"
  );
}

/**
 * Partition layered functions into disjoint 50-100 function leaf-first batches grouped by
 * `(levelBand, subsystem, className)` with ZERO shared files across batches.
 */
export function partitionIntoDisjointBatches(
  layered: LayeredNode[],
  opts: {
    minBatch?: number;
    maxBatch?: number;
    sdk?: SdkIndexData;
    linuxTypes?: Map<string, LinuxLayoutClass>;
    decompileMap?: Map<string, string>;
  } = {},
): BatchPacket[] {
  const minBatch = opts.minBatch ?? 50;
  const maxBatch = Math.max(minBatch, opts.maxBatch ?? 100);
  const byId = new Map<number, LayeredNode>();
  for (const n of layered) byId.set(n.id, n);

  // Leaf-first level bands: 0 (pure leaves), 1, 2, 3+ (orchestrators)
  const bandOf = (lvl: number) => (lvl <= 2 ? lvl : 3);

  // Group into (band, subsystem) buckets
  const buckets = new Map<string, { band: number; subsystem: string; nodes: LayeredNode[] }>();
  for (const n of layered) {
    const band = bandOf(n.level);
    const key = `${band}:${n.subsystem}`;
    let b = buckets.get(key);
    if (!b) {
      b = { band, subsystem: n.subsystem, nodes: [] };
      buckets.set(key, b);
    }
    b.nodes.push(n);
  }

  // Sort buckets leaf-first (band asc), ARK game subsystems ahead of engine subsystems, then largest first
  const sortedBuckets = [...buckets.values()].sort((a, b) => {
    if (a.band !== b.band) return a.band - b.band;
    const aArk = ARK_GAME_MODULES.has(a.subsystem) ? 0 : 1;
    const bArk = ARK_GAME_MODULES.has(b.subsystem) ? 0 : 1;
    if (aArk !== bArk) return aArk - bArk;
    return b.nodes.length - a.nodes.length || a.subsystem.localeCompare(b.subsystem);
  });

  // Pack each (band, subsystem) bucket into chunks of [minBatch, maxBatch], keeping classes whole
  // unless a single class exceeds maxBatch (in which case we shard it into disjoint files).
  interface DraftBatch {
    subsystem: string;
    nodes: LayeredNode[];
    fileOwners: Map<number, string>;
  }
  const drafts: DraftBatch[] = [];
  const usedGlobalFiles = new Set<string>();

  for (const bucket of sortedBuckets) {
    // Group bucket's nodes by className (deterministic order: level asc, flat-snapshot first, name asc)
    const byClass = new Map<string, LayeredNode[]>();
    for (const n of bucket.nodes) {
      const cls = n.className ?? "__free__";
      let arr = byClass.get(cls);
      if (!arr) {
        arr = [];
        byClass.set(cls, arr);
      }
      arr.push(n);
    }
    const classGroups = [...byClass.entries()]
      .map(([cls, arr]) => {
        arr.sort(
          (a, b) =>
            a.level - b.level ||
            (a.replayClass === "flat-snapshot" ? 0 : 1) - (b.replayClass === "flat-snapshot" ? 0 : 1) ||
            a.cleanName.localeCompare(b.cleanName) ||
            a.winRva - b.winRva,
        );
        return { cls, arr };
      })
      .sort((a, b) => b.arr.length - a.arr.length || a.cls.localeCompare(b.cls));

    // Split any oversized class (> maxBatch) into disjoint shards
    const units: { cls: string; shard: number; arr: LayeredNode[] }[] = [];
    for (const g of classGroups) {
      if (g.arr.length <= maxBatch) {
        units.push({ cls: g.cls, shard: 0, arr: g.arr });
      } else {
        const numShards = Math.ceil(g.arr.length / maxBatch);
        const perShard = Math.ceil(g.arr.length / numShards);
        for (let s = 0; s < numShards; s++) {
          units.push({ cls: g.cls, shard: s + 1, arr: g.arr.slice(s * perShard, (s + 1) * perShard) });
        }
      }
    }

    // Greedy bin packing into chunks <= maxBatch
    const chunks: { units: { cls: string; shard: number; arr: LayeredNode[] }[]; count: number }[] = [];
    for (const u of units) {
      const fit = chunks.find((c) => c.count + u.arr.length <= maxBatch);
      if (fit) {
        fit.units.push(u);
        fit.count += u.arr.length;
      } else {
        chunks.push({ units: [u], count: u.arr.length });
      }
    }

    // Rebalance trailing under-filled chunk (< minBatch) if there's another chunk in the same bucket with room
    if (chunks.length >= 2) {
      const last = chunks[chunks.length - 1]!;
      const prev = chunks[chunks.length - 2]!;
      if (last.count < minBatch && prev.count + last.count <= maxBatch) {
        prev.units.push(...last.units);
        prev.count += last.count;
        chunks.pop();
      } else if (last.count < minBatch && prev.count > minBatch) {
        // Move smaller units from prev into last so both sit closer to [minBatch, maxBatch]
        while (last.count < minBatch && prev.units.length > 1) {
          const moved = prev.units[prev.units.length - 1]!;
          if (prev.count - moved.arr.length < minBatch || last.count + moved.arr.length > maxBatch) break;
          prev.units.pop();
          prev.count -= moved.arr.length;
          last.units.push(moved);
          last.count += moved.arr.length;
        }
      }
    }

    for (const ch of chunks) {
      const batchIndex = drafts.length + 1;
      const batchId = `batch-${String(batchIndex).padStart(3, "0")}-${bucket.subsystem}`;
      const crateDir = `ports/${batchId}`;
      const nodes: LayeredNode[] = [];
      const fileOwners = new Map<number, string>();
      for (const u of ch.units) {
        const stem = slugify(u.cls) + (u.shard > 0 ? `_p${u.shard}` : "");
        let relFile = `${crateDir}/src/${stem}.rs`;
        let suffix = 2;
        while (usedGlobalFiles.has(relFile)) {
          relFile = `${crateDir}/src/${stem}_${suffix++}.rs`;
        }
        usedGlobalFiles.add(relFile);
        for (const fn of u.arr) {
          nodes.push(fn);
          fileOwners.set(fn.id, relFile);
        }
      }
      drafts.push({ subsystem: bucket.subsystem, nodes, fileOwners });
    }
  }

  // Merge tiny trailing drafts (< minBatch) from different subsystems in the SAME level band
  // only when the combined count stays <= maxBatch (keeps batches within 50-100 while preserving disjoint files).
  const mergedDrafts: DraftBatch[] = [];
  const smallByBand = new Map<number, DraftBatch[]>();
  for (const d of drafts) {
    if (d.nodes.length >= minBatch) {
      mergedDrafts.push(d);
    } else {
      const band = bandOf(Math.max(...d.nodes.map((n) => n.level)));
      const arr = smallByBand.get(band) ?? [];
      arr.push(d);
      smallByBand.set(band, arr);
    }
  }
  for (const [, smalls] of [...smallByBand.entries()].sort((a, b) => a[0] - b[0])) {
    smalls.sort((a, b) => b.nodes.length - a.nodes.length);
    let cur: DraftBatch | null = null;
    const flushSmall = (s: DraftBatch) => {
      if (s.nodes.length < minBatch) {
        const sBand = bandOf(Math.max(...s.nodes.map((n) => n.level)));
        const host =
          mergedDrafts.find(
            (m) =>
              m.subsystem === s.subsystem &&
              bandOf(Math.max(...m.nodes.map((n) => n.level))) === sBand &&
              m.nodes.length + s.nodes.length <= maxBatch,
          ) ??
          mergedDrafts.find(
            (m) => bandOf(Math.max(...m.nodes.map((n) => n.level))) === sBand && m.nodes.length + s.nodes.length <= maxBatch,
          );
        if (host) {
          host.nodes.push(...s.nodes);
          for (const [id, f] of s.fileOwners) host.fileOwners.set(id, f);
          if (host.subsystem !== s.subsystem) host.subsystem = "mixed-leaf";
          return;
        }
      }
      mergedDrafts.push(s);
    };
    for (const s of smalls) {
      if (!cur) {
        cur = { subsystem: s.subsystem, nodes: [...s.nodes], fileOwners: new Map(s.fileOwners) };
      } else if (cur.nodes.length + s.nodes.length <= maxBatch) {
        cur.nodes.push(...s.nodes);
        for (const [id, f] of s.fileOwners) cur.fileOwners.set(id, f);
        if (cur.subsystem !== s.subsystem) cur.subsystem = "mixed-leaf";
      } else {
        flushSmall(cur);
        cur = { subsystem: s.subsystem, nodes: [...s.nodes], fileOwners: new Map(s.fileOwners) };
      }
    }
    if (cur) flushSmall(cur);
  }

  // Re-sort merged batches leaf-first so batch numbers increase monotonically with topological depth
  mergedDrafts.sort((a, b) => {
    const aMin = Math.min(...a.nodes.map((n) => n.level));
    const bMin = Math.min(...b.nodes.map((n) => n.level));
    if (aMin !== bMin) return aMin - bMin;
    const aMax = Math.max(...a.nodes.map((n) => n.level));
    const bMax = Math.max(...b.nodes.map((n) => n.level));
    if (aMax !== bMax) return aMax - bMax;
    return a.subsystem.localeCompare(b.subsystem) || b.nodes.length - a.nodes.length;
  });

  // Assign final batch IDs + guaranteed disjoint per-batch crate directories & file paths
  const nodeToBatchIdx = new Map<number, number>();
  const finalBatchIds: string[] = [];
  for (let i = 0; i < mergedDrafts.length; i++) {
    const d = mergedDrafts[i]!;
    const batchId = `batch-${String(i + 1).padStart(3, "0")}-${d.subsystem}`;
    finalBatchIds.push(batchId);
    for (const n of d.nodes) nodeToBatchIdx.set(n.id, i);
  }

  // Compute inter-batch dependencies and wave numbers (DAG over batches; cycle-safe via level fallback)
  const batchDeps: Set<number>[] = mergedDrafts.map(() => new Set<number>());
  for (let i = 0; i < mergedDrafts.length; i++) {
    for (const n of mergedDrafts[i]!.nodes) {
      for (const calleeId of n.callees) {
        const targetBatch = nodeToBatchIdx.get(calleeId);
        if (targetBatch !== undefined && targetBatch !== i) {
          batchDeps[i]!.add(targetBatch);
        }
      }
    }
  }

  // Compute execution wave per batch using Tarjan over the batch graph (handles rare mutual batch edges cleanly)
  const batchAdj = new Map<number, number[]>();
  for (let i = 0; i < mergedDrafts.length; i++) batchAdj.set(i, [...batchDeps[i]!]);
  const batchScc = tarjanScc(
    mergedDrafts.map((_, i) => i),
    batchAdj,
  );
  const sccWave = new Int32Array(batchScc.sccs.length).fill(0);
  for (let s = 0; s < batchScc.sccs.length; s++) {
    let w = 0;
    for (const bi of batchScc.sccs[s]!) {
      for (const dep of batchDeps[bi]!) {
        const depScc = batchScc.nodeToScc.get(dep)!;
        if (depScc !== s) w = Math.max(w, sccWave[depScc]! + 1);
      }
    }
    sccWave[s] = w;
  }

  // Emit finalized BatchPacket objects with deduplicated struct layouts
  const packets: BatchPacket[] = [];
  const sdkCache = new Map<string, { size: number; bases: string[]; fields: SdkFieldInfo[] } | null>();

  const lookupStructLayout = (className: string): StructLayoutSummary | null => {
    let sdkRes = sdkCache.get(className);
    if (sdkRes === undefined) {
      sdkRes = opts.sdk ? (resolveSdkClassFields(opts.sdk, className, 64) ?? null) : null;
      sdkCache.set(className, sdkRes);
    }
    const linuxCls = opts.linuxTypes?.get(className);
    if (!sdkRes && !linuxCls) return null;
    return {
      class_name: className,
      win_size: sdkRes?.size ?? null,
      linux_size: linuxCls && linuxCls.size > 0 ? linuxCls.size : null,
      bases: sdkRes?.bases.length ? sdkRes.bases : (linuxCls?.bases ?? []),
      win_fields: (sdkRes?.fields ?? []).map((f) => ({
        owner: f.owner,
        name: f.name,
        offset: f.offset,
        size: f.size,
        type: f.tyName,
        ...(f.bitfield ? { bitfield: f.bitfield } : {}),
      })),
      linux_fields: (linuxCls?.fields ?? []).slice(0, 64),
    };
  };

  for (let i = 0; i < mergedDrafts.length; i++) {
    const d = mergedDrafts[i]!;
    const batchId = finalBatchIds[i]!;
    const crateName = batchId.replace(/-/g, "_");
    const crateDir = `ports/${batchId}`;
    const wave = sccWave[batchScc.nodeToScc.get(i)!]!;

    const ownedFilesSet = new Set<string>([`${crateDir}/Cargo.toml`, `${crateDir}/src/lib.rs`]);
    const structLayouts: Record<string, StructLayoutSummary> = {};
    let flatCount = 0;
    let subCount = 0;
    let linuxMappedCount = 0;
    let l0 = 0;
    let l1 = 0;
    let l2 = 0;
    let l3p = 0;
    let cycleCount = 0;
    let levelMin = Infinity;
    let levelMax = 0;

    // Normalize file paths cleanly under the final batchId directory
    const localFileStemMap = new Map<string, string>();
    const functions: BatchFunctionSpec[] = d.nodes.map((n) => {
      const origFile = d.fileOwners.get(n.id) ?? `${crateDir}/src/misc.rs`;
      const baseName = path.basename(origFile);
      let finalFile = localFileStemMap.get(origFile);
      if (!finalFile) {
        finalFile = `${crateDir}/src/${baseName}`;
        let k = 2;
        while (ownedFilesSet.has(finalFile)) {
          finalFile = `${crateDir}/src/${baseName.replace(/\.rs$/, "")}_${k++}.rs`;
        }
        localFileStemMap.set(origFile, finalFile);
        ownedFilesSet.add(finalFile);
      }

      if (n.replayClass === "flat-snapshot") flatCount++;
      else subCount++;
      if (n.linuxAddr !== null) linuxMappedCount++;
      if (n.level === 0) l0++;
      else if (n.level === 1) l1++;
      else if (n.level === 2) l2++;
      else l3p++;
      if (n.inCycle) cycleCount++;
      if (n.level < levelMin) levelMin = n.level;
      if (n.level > levelMax) levelMax = n.level;

      const calleesInGraph: string[] = [];
      const calledLeaves: string[] = [];
      const structRefs = new Set<string>();
      if (n.className) structRefs.add(n.className);

      for (const cid of n.callees) {
        const callee = byId.get(cid);
        if (!callee) continue;
        calleesInGraph.push(callee.cleanName);
        if (callee.level === 0) calledLeaves.push(callee.cleanName);
        if (callee.className) structRefs.add(callee.className);
      }

      for (const refCls of structRefs) {
        if (!(refCls in structLayouts)) {
          const layout = lookupStructLayout(refCls);
          if (layout) structLayouts[refCls] = layout;
        }
      }

      const decompiledSource = opts.decompileMap?.get(n.cleanName) ?? opts.decompileMap?.get(n.mangled) ?? null;

      return {
        mangled: n.mangled,
        demangled: n.cleanName,
        port_symbol: n.portSymbol,
        win_rva: `0x${n.winRva.toString(16)}`,
        win_size: n.winSize,
        linux_addr: n.linuxAddr !== null ? `0x${n.linuxAddr.toString(16)}` : null,
        linux_size: n.linuxSize,
        signature: n.signature,
        ret_kind: n.retKind,
        class_name: n.className,
        subsystem: n.subsystem,
        level: n.level,
        scc_id: n.sccId,
        scc_size: n.sccSize,
        in_cycle: n.inCycle,
        called_leaves: calledLeaves.slice(0, 32),
        callees_in_graph: calleesInGraph.slice(0, 32),
        callers_count: n.callersCount,
        struct_refs: [...structRefs].slice(0, 12),
        this_size_win: n.thisSizeWin,
        this_size_linux: n.thisSizeLinux,
        replay_class: n.replayClass,
        replay_reasons: n.replayReasons,
        file_owner: finalFile,
        decompiled_source: decompiledSource,
      };
    });

    packets.push({
      schema_version: 1,
      batch_id: batchId,
      subsystem: d.subsystem,
      wave,
      level_min: levelMin === Infinity ? 0 : levelMin,
      level_max: levelMax,
      crate_name: crateName,
      crate_dir: crateDir,
      owned_files: [...ownedFilesSet].sort(),
      depends_on_batches: [...batchDeps[i]!].map((depIdx) => finalBatchIds[depIdx]!).sort(),
      counts: {
        total: functions.length,
        flat_snapshot: flatCount,
        subsystem_replayable: subCount,
        linux_mapped: linuxMappedCount,
        level_0: l0,
        level_1: l1,
        level_2: l2,
        level_3_plus: l3p,
        in_cycles: cycleCount,
      },
      struct_layouts: structLayouts,
      functions,
    });
  }

  return packets;
}

/** Verify zero files are owned by more than one batch. */
export function verifyDisjointBatches(batches: BatchPacket[]): { ok: boolean; sharedFiles: string[] } {
  const seen = new Map<string, string>();
  const shared: string[] = [];
  for (const b of batches) {
    for (const f of b.owned_files) {
      const prev = seen.get(f);
      if (prev && prev !== b.batch_id) shared.push(`${f} (${prev} vs ${b.batch_id})`);
      else seen.set(f, b.batch_id);
    }
  }
  return { ok: shared.length === 0, sharedFiles: shared };
}

/** Optional scan of a Ghidra decompile directory (`*.c`) mapping function names to source paths. */
function scanDecompileDir(dir?: string): Map<string, string> {
  const map = new Map<string, string>();
  if (!dir || !existsSync(dir)) return map;
  const walk = (d: string, depth: number) => {
    if (depth > 4) return;
    for (const ent of readdirSync(d, { withFileTypes: true })) {
      const full = path.join(d, ent.name);
      if (ent.isDirectory()) walk(full, depth + 1);
      else if (ent.isFile() && (ent.name.endsWith(".c") || ent.name.endsWith(".cpp"))) {
        const stem = ent.name.replace(/\.(?:c|cpp)$/, "");
        map.set(stem.replace(/__/g, "::"), full);
      }
    }
  };
  walk(dir, 0);
  return map;
}

export interface PlanOptions {
  scope?: "server" | "ark";
  limit?: number | null;
  minBatch?: number;
  maxBatch?: number;
  executedDumpPath?: string;
  decompileDir?: string;
  outDir?: string;
  writeBatches?: boolean;
}

/** End-to-end planner over real `ShooterGameServer.pdb` indices. */
export function buildPortPlan(opts: PlanOptions = {}): { manifest: PlanManifest; batches: BatchPacket[] } {
  const scope = opts.scope ?? "ark";
  const limit = opts.limit ?? null;
  const minBatch = opts.minBatch ?? 50;
  const maxBatch = opts.maxBatch ?? 100;
  const outDir = opts.outDir ?? path.join(REPO, "target", "port-factory");

  const indices = ensureServerIndices(REPO);
  const winidx = loadWinIndex(indices.winidx);
  const sdk = loadSdkIndex(indices.sdkidx);
  const linuxMap = indices.linuxMap && existsSync(indices.linuxMap) ? loadLinuxMap(indices.linuxMap) : undefined;
  const linuxTypesPath = defaultLinuxTypesTsv();
  const linuxTypes = linuxTypesPath ? loadLinuxTypesTsv(linuxTypesPath) : undefined;
  const decompileMap = scanDecompileDir(opts.decompileDir);

  let executedAddrs: Set<number> | null = null;
  if (opts.executedDumpPath && existsSync(opts.executedDumpPath)) {
    const parsed = parseCoverage(readFileSync(opts.executedDumpPath, "utf8"));
    executedAddrs = new Set(parsed.hits.keys());
  }

  let strippedRefl = 0;
  let strippedUi = 0;
  let strippedTp = 0;
  let strippedStubs = 0;
  let portableServerFuncs = 0;
  let arkGameFuncs = 0;

  const candidateNodes: CallGraphNode[] = [];
  for (const fn of winidx.funcs) {
    const clean = cleanSymbolName(fn.pretty);
    if (COMPILER_STUB_RE.test(clean) || COMPILER_STUB_RE.test(fn.mangled)) {
      strippedStubs++;
      continue;
    }
    const subsystem = classifyWinFuncModule(fn.pretty, fn.mangled);
    const category = categorizeModule(subsystem);
    if (category === "reflection_gen") {
      strippedRefl++;
      continue;
    }
    if (category === "client_ui") {
      strippedUi++;
      continue;
    }
    if (category === "thirdparty") {
      strippedTp++;
      continue;
    }
    portableServerFuncs++;
    if (category === "ark_game") arkGameFuncs++;
    if (scope === "ark" && category !== "ark_game") continue;

    const lm = linuxMap?.byCleanName.get(clean);
    if (executedAddrs && (!lm || !executedAddrs.has(lm.addr))) continue;

    const className = extractClassName(clean);
    const sdkCls = className ? sdk.byName.get(className) : undefined;
    const linuxCls = className ? linuxTypes?.get(className) : undefined;

    const callees: number[] = [];
    const allCalleeNames: string[] = [];
    const cEnd = fn.calleesStart + fn.calleesLen;
    for (let j = fn.calleesStart; j < cEnd; j++) {
      const cid = winidx.callees[j]!;
      callees.push(cid);
      const cf = winidx.funcs[cid];
      if (cf) allCalleeNames.push(cf.pretty);
    }

    candidateNodes.push({
      id: fn.id,
      mangled: fn.mangled,
      demangled: fn.pretty,
      cleanName: clean,
      winRva: fn.rva,
      winSize: fn.size,
      linuxAddr: lm ? lm.addr : null,
      linuxSize: lm ? lm.size : null,
      className,
      subsystem,
      category,
      callees,
      callersCount: fn.callersLen,
      isVirtual: winidx.vtableFuncIds.has(fn.id),
      thisSizeWin: sdkCls ? sdkCls.size : null,
      thisSizeLinux: linuxCls && linuxCls.size > 0 ? linuxCls.size : null,
      allCalleeNames,
    });
  }

  // First compute full leaf-first layers over the complete selected scope so levels are exact
  // (never distorted by `--limit` truncation!).
  const fullLayered = computeLeafFirstLayers(candidateNodes);

  // If `--limit N` is requested, select the first N leaf-first functions (prioritizing Level 0->1->2,
  // flat-snapshot & Linux-mapped functions first so the limited packet is immediately actionable).
  let selectedNodes = fullLayered.layered;
  if (limit !== null && limit > 0 && selectedNodes.length > limit) {
    selectedNodes = [...fullLayered.layered]
      .sort(
        (a, b) =>
          a.level - b.level ||
          (a.replayClass === "flat-snapshot" ? 0 : 1) - (b.replayClass === "flat-snapshot" ? 0 : 1) ||
          (a.linuxAddr !== null ? 0 : 1) - (b.linuxAddr !== null ? 0 : 1) ||
          a.subsystem.localeCompare(b.subsystem) ||
          a.cleanName.localeCompare(b.cleanName),
      )
      .slice(0, limit);
  }

  const batches = partitionIntoDisjointBatches(selectedNodes, {
    minBatch,
    maxBatch,
    sdk,
    linuxTypes,
    decompileMap,
  });

  const disjoint = verifyDisjointBatches(batches);
  if (!disjoint.ok) {
    throw new Error(`internal batch partition error: shared files detected: ${disjoint.sharedFiles.slice(0, 5).join(", ")}`);
  }

  // Compute exact graph stats over the selected set (and level counts)
  const levelCounts: Record<string, number> = {};
  let maxLevel = 0;
  let l0Pure = 0;
  let l0to2 = 0;
  let l0to2Flat = 0;
  let flatTotal = 0;
  let subTotal = 0;
  let linuxMappedTotal = 0;
  for (const n of selectedNodes) {
    const key = String(n.level);
    levelCounts[key] = (levelCounts[key] ?? 0) + 1;
    if (n.level > maxLevel) maxLevel = n.level;
    if (n.level === 0) l0Pure++;
    if (n.level <= 2) {
      l0to2++;
      if (n.replayClass === "flat-snapshot") l0to2Flat++;
    }
    if (n.replayClass === "flat-snapshot") flatTotal++;
    else subTotal++;
    if (n.linuxAddr !== null) linuxMappedTotal++;
  }

  const sizes = batches.map((b) => b.counts.total).sort((a, b) => a - b);
  const totalWaves = batches.reduce((m, b) => Math.max(m, b.wave + 1), 0);

  const manifest: PlanManifest = {
    schema_version: 1,
    generated_at: new Date().toISOString(),
    source_winidx: winidx.path,
    source_sdkidx: sdk.path,
    source_linux_map: linuxMap?.path ?? null,
    scope,
    limit,
    min_batch: minBatch,
    max_batch: maxBatch,
    pdb_totals: {
      raw_funcs: winidx.funcs.length,
      stripped_reflection_gen: strippedRefl,
      stripped_client_ui: strippedUi,
      stripped_thirdparty: strippedTp,
      stripped_compiler_stubs: strippedStubs,
      portable_server_funcs: portableServerFuncs,
      ark_game_funcs: arkGameFuncs,
      selected_funcs: selectedNodes.length,
    },
    graph_stats: {
      total_nodes: selectedNodes.length,
      total_edges: fullLayered.totalEdges,
      scc_count: fullLayered.sccCount,
      cyclic_sccs: fullLayered.cyclicSccs,
      nodes_in_cycles: fullLayered.nodesInCycles,
      max_level: maxLevel,
      level_counts: levelCounts,
      level_0_pure_leaves: l0Pure,
      level_0_to_2_total: l0to2,
      level_0_to_2_flat_snapshot: l0to2Flat,
      flat_snapshot_total: flatTotal,
      subsystem_replayable_total: subTotal,
      linux_mapped_total: linuxMappedTotal,
    },
    batch_stats: {
      total_batches: batches.length,
      total_waves: totalWaves,
      min_size: sizes[0] ?? 0,
      max_size: sizes[sizes.length - 1] ?? 0,
      median_size: sizes.length ? sizes[Math.floor(sizes.length / 2)]! : 0,
      shared_files_across_batches: disjoint.sharedFiles.length,
      disjoint_verified: disjoint.ok,
    },
    batches: batches.map((b) => ({
      batch_id: b.batch_id,
      file: `batches/${b.batch_id}.json`,
      subsystem: b.subsystem,
      wave: b.wave,
      level_min: b.level_min,
      level_max: b.level_max,
      total: b.counts.total,
      flat_snapshot: b.counts.flat_snapshot,
      linux_mapped: b.counts.linux_mapped,
      depends_on: b.depends_on_batches,
    })),
  };

  if (opts.writeBatches !== false) {
    const batchDir = path.join(outDir, "batches");
    if (existsSync(batchDir)) rmSync(batchDir, { recursive: true, force: true });
    mkdirSync(batchDir, { recursive: true });
    for (const b of batches) {
      writeFileSync(path.join(batchDir, `${b.batch_id}.json`), JSON.stringify(b, null, 2) + "\n");
    }
    writeFileSync(path.join(outDir, "manifest.json"), JSON.stringify(manifest, null, 2) + "\n");
  }

  return { manifest, batches };
}

function flagValue(args: string[], flag: string): string | undefined {
  const i = args.indexOf(flag);
  return i >= 0 && args[i + 1] && !args[i + 1]!.startsWith("--") ? args[i + 1] : undefined;
}

export function cmdPlan(args: string[]): number {
  if (args.includes("--help") || args.includes("-h")) {
    console.log(
      [
        "usage: bun tools/port-factory/plan.ts [options]",
        "  --scope <ark|server>     ARK game code only (default: ark) or all portable server code",
        "  --limit <N>              emit leaf-first batches for top N functions",
        "  --min-batch <N>          minimum target functions per batch (default: 50)",
        "  --max-batch <N>          maximum functions per batch (default: 100)",
        "  --executed <file>        optional coverage.txt to restrict to executed functions",
        "  --decompile-dir <dir>    optional Ghidra decompile dir to attach .c source paths",
        "  --out-dir <dir>          output directory (default: target/port-factory)",
        "  --json                   print manifest JSON to stdout",
      ].join("\n"),
    );
    return 0;
  }

  const scopeRaw = flagValue(args, "--scope") ?? "ark";
  if (scopeRaw !== "ark" && scopeRaw !== "server") {
    console.error(`invalid --scope "${scopeRaw}" (expected ark or server)`);
    return 2;
  }
  const limitStr = flagValue(args, "--limit");
  const limit = limitStr !== undefined ? Number(limitStr) : null;
  const minBatch = Number(flagValue(args, "--min-batch") ?? "50");
  const maxBatch = Number(flagValue(args, "--max-batch") ?? "100");
  const outDir = path.resolve(flagValue(args, "--out-dir") ?? path.join(REPO, "target", "port-factory"));

  const t0 = performance.now();
  const { manifest } = buildPortPlan({
    scope: scopeRaw,
    limit,
    minBatch,
    maxBatch,
    executedDumpPath: flagValue(args, "--executed"),
    decompileDir: flagValue(args, "--decompile-dir"),
    outDir,
    writeBatches: true,
  });
  const ms = Math.round(performance.now() - t0);

  if (args.includes("--json")) {
    console.log(JSON.stringify(manifest, null, 2));
    return 0;
  }

  const p = manifest.pdb_totals;
  const g = manifest.graph_stats;
  const b = manifest.batch_stats;
  console.log(`Stage 88.7 Leaf-First Call-Graph Plan (${scopeRaw}${limit ? `, --limit ${limit}` : ""}, ${ms} ms)`);
  console.log(
    `  ShooterGameServer.pdb: ${p.raw_funcs.toLocaleString()} raw -> stripped ${p.stripped_reflection_gen.toLocaleString()} reflection-gen, ` +
    `${p.stripped_client_ui.toLocaleString()} client-ui, ${p.stripped_thirdparty.toLocaleString()} thirdparty, ${p.stripped_compiler_stubs.toLocaleString()} stubs`,
  );
  console.log(
    `  Portable server: ${p.portable_server_funcs.toLocaleString()} total (${p.ark_game_funcs.toLocaleString()} ARK game) | selected: ${p.selected_funcs.toLocaleString()}`,
  );
  console.log(
    `  Call graph: ${g.total_nodes.toLocaleString()} nodes, ${g.total_edges.toLocaleString()} edges, ${g.scc_count.toLocaleString()} SCCs ` +
    `(${g.cyclic_sccs} cyclic SCCs / ${g.nodes_in_cycles} nodes in cycles, max level ${g.max_level})`,
  );
  const flatPct = g.total_nodes > 0 ? ((g.flat_snapshot_total / g.total_nodes) * 100).toFixed(1) : "0.0";
  console.log(
    `  Leaf layers: Level 0 pure leaves=${g.level_0_pure_leaves.toLocaleString()}, Level 0-2=${g.level_0_to_2_total.toLocaleString()} ` +
    `(flat-snapshot=${g.level_0_to_2_flat_snapshot.toLocaleString()}) | total flat-snapshot=${g.flat_snapshot_total.toLocaleString()} (${flatPct}%), ` +
    `subsystem=${g.subsystem_replayable_total.toLocaleString()}, Linux-mapped=${g.linux_mapped_total.toLocaleString()}`,
  );
  console.log(
    `  Disjoint batches: ${b.total_batches} packets across ${b.total_waves} waves ` +
    `(size min=${b.min_size}, median=${b.median_size}, max=${b.max_size}; shared_files=${b.shared_files_across_batches})`,
  );
  for (const row of manifest.batches.slice(0, 12)) {
    console.log(
      `    ${row.batch_id.padEnd(28)} wave=${String(row.wave).padStart(2)} lvl=${row.level_min}-${row.level_max} ` +
      `fns=${String(row.total).padStart(3)} flat=${String(row.flat_snapshot).padStart(3)} linux=${String(row.linux_mapped).padStart(3)} deps=${row.depends_on.length}`,
    );
  }
  if (manifest.batches.length > 12) console.log(`    ... (+${manifest.batches.length - 12} more batches)`);
  console.log(`  wrote ${path.join(outDir, "manifest.json")} + ${b.total_batches} batch JSONs`);
  return 0;
}

if (import.meta.main) {
  process.exit(cmdPlan(process.argv.slice(2)));
}

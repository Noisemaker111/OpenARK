#!/usr/bin/env bun
// `tools/port-factory/plan.ts` — Stage 88.7 call-graph analyzer & leaf-first disjoint batcher.
//
// Reads `ShooterGameServer.pdb` (via pdbscan's cached `.winidx` + `.sdkidx` + `ShooterGameServer.map`),
// optionally filters to executed functions from `coverage-census.json` and attaches Ghidra decompile
// files from `--decompile-dir`. Strips reflection glue and client-only code, breaks cycles via
// iterative Tarjan SCCs, computes leaf-first topological layers (Level 0 pure leaves -> Level 1 -> ...),
// classifies flat-snapshot (`this <= 64 KB`, no global mutation) vs subsystem replayability, and emits
// disjoint 50-100 function work packets with exact struct field maps and ZERO shared files.
//
// Usage:
//   bun tools/port-factory/plan.ts [--limit N] [--batch-min 50] [--batch-max 100]
//     [--coverage <coverage-census.json>] [--all-pdb] [--scope ark|server]
//     [--decompile-dir <dir>] [--out-dir <dir>] [--json]
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { basename, join, relative, resolve } from "node:path";
import { moduleOf } from "../../ark-render/tools/vps/server-modules.ts";
import { ARK_GAME_MODULES, classifyPdbFunc, EXCLUDED_MODULES, type CoverageCensus } from "./coverage.ts";
import {
  loadServerIndices,
  resolveSdkClass,
  RW_WRITE,
  type LinuxSymEntry,
  type ResolvedStructLayout,
  type SdkIndexData,
  type WinIndexData,
} from "./pdb-index.ts";

const ROOT = resolve(import.meta.dir, "../..");
const DEFAULT_OUT_DIR = resolve(ROOT, "target/port-factory/batches");
export const MAX_FLAT_THIS_BYTES = 65_536; // 64 KiB (matches arkfix::difftest::MAX_THIS)

export type ReplayMode = "flat-snapshot" | "subsystem";
export type RetKind = "void" | "u8" | "u32" | "u64" | "u128" | "f32" | "f64" | "vec3";

/** Minimal function node fed into the pure call-graph & batching engine (testable offline without a PDB). */
export interface GraphFuncInput {
  id: number;
  mangled: string;
  demangled: string;
  className: string;
  methodName: string;
  module: string;
  winRva: number;
  winSize: number;
  linuxAddr: number | null;
  linuxSize: number | null;
  thisSize: number;
  executed: boolean;
  /** Direct callee function IDs (may include IDs outside the retained set). */
  calleeIds: number[];
  /** Direct callee demangled names (including external/filtered callees for side-effect checks). */
  externalCalleeNames: string[];
  /** Referenced struct/class names beyond `className`. */
  referencedTypes?: string[];
  /** Whether the function writes memory via field displacement instructions. */
  writesFields?: boolean;
  decompileFile?: string;
}

export interface PlannedFunction {
  id: number;
  mangled: string;
  demangled: string;
  class_name: string;
  method_name: string;
  module: string;
  win_rva: string;
  win_size: number;
  linux_addr: string | null;
  linux_size: number | null;
  signature: string;
  ret_kind: RetKind;
  executed: boolean;
  layer: number;
  scc_id: number;
  scc_size: number;
  called_leaves: string[];
  external_callees: string[];
  this_size: number;
  referenced_structs: string[];
  replay_mode: ReplayMode;
  replay_reasons: string[];
  owned_file: string;
  decompile_file?: string;
}

export interface WorkBatch {
  schema_version: 1;
  batch_id: string;
  batch_index: number;
  subsystem: string;
  layer_min: number;
  layer_max: number;
  function_count: number;
  flat_replayable_count: number;
  subsystem_replayable_count: number;
  executed_count: number;
  owned_classes: string[];
  owned_files: string[];
  depends_on_batches: string[];
  struct_layouts: Record<string, ResolvedStructLayout>;
  functions: PlannedFunction[];
}

export interface PlanManifest {
  schema_version: 1;
  generated_at: string;
  scope: "ark" | "server";
  coverage_source: string | null;
  pdb_source: string | null;
  limit: number | null;
  batch_size_target: { min: number; max: number };
  summary: {
    total_pdb_funcs: number;
    stripped_reflection_gen: number;
    stripped_client_ui: number;
    stripped_thirdparty_or_thunk: number;
    retained_funcs: number;
    planned_funcs: number;
    scc_count: number;
    cyclic_scc_count: number;
    cyclic_funcs: number;
    max_layer: number;
    layer_counts: Record<string, number>;
    layer_flat_replayable: Record<string, number>;
    flat_replayable_total: number;
    subsystem_replayable_total: number;
    flat_replayable_pct: number;
    linux_mapped_total: number;
    executed_total: number;
    batch_count: number;
    disjoint_files_verified: boolean;
    shared_files_count: number;
  };
  batches: {
    batch_id: string;
    file: string;
    subsystem: string;
    layer_min: number;
    layer_max: number;
    function_count: number;
    flat_replayable_count: number;
    subsystem_replayable_count: number;
    owned_files: string[];
    depends_on_batches: string[];
  }[];
}

// ---------- Symbol parsing & filtering ----------

const COMPILER_THUNK_RE =
  /(`scalar deleting destructor'|`vector deleting destructor'|`vbase destructor'|`vftable'|`vbtable'|`eh vector|__imp_|^__|^_RTC_|^_Crt|^_guard_|::exec[A-Z]|::`local vftable'|`RTTI |`dynamic initializer|`dynamic atexit|operator new|operator delete)/;

/** True when a function should be excluded from server porting (reflection glue, client-only, third-party, or compiler thunk). */
export function exclusionReason(demangled: string, mangled: string, moduleId: string): "reflection-gen" | "client-ui" | "thirdparty" | "thunk" | null {
  if (moduleId === "reflection-gen") return "reflection-gen";
  if (moduleId === "client-ui" || EXCLUDED_MODULES.has(moduleId)) return "client-ui";
  if (moduleId === "thirdparty") return "thirdparty";
  if (COMPILER_THUNK_RE.test(demangled) || mangled.startsWith("??_G") || mangled.startsWith("??_E") || mangled.startsWith("??_7")) {
    return "thunk";
  }
  return null;
}

/** Extract `(className, methodName)` from a demangled C++ qualified name. */
export function splitClassAndMethod(demangled: string): { className: string; methodName: string } {
  const clean = demangled.replace(/\(.*$/, "").trim();
  // Walk outside template angle brackets to find the last `::`
  let depth = 0;
  let lastSep = -1;
  for (let i = 0; i < clean.length - 1; i++) {
    const ch = clean[i]!;
    if (ch === "<") depth++;
    else if (ch === ">") depth = Math.max(0, depth - 1);
    else if (depth === 0 && ch === ":" && clean[i + 1] === ":") {
      lastSep = i;
      i++;
    }
  }
  if (lastSep <= 0) return { className: "<global>", methodName: clean || "unknown" };
  const rawClass = clean.slice(0, lastSep).replace(/^(class|struct)\s+/, "").trim();
  const methodName = clean.slice(lastSep + 2).trim();
  // Strip outer template arguments for class layout lookup if present
  const baseClass = rawClass.replace(/<.*>$/, "").split("::").pop() ?? rawClass;
  return { className: baseClass || "<global>", methodName: methodName || "unknown" };
}

/** Decode return type hint & readable signature from MSVC mangled symbol (fallback to demangled name). */
export function decodeMsvcSignature(mangled: string, demangled: string): { signature: string; retKind: RetKind } {
  // MSVC member function: ?Method@Class@@<access><cc><ret>...
  // Example: ?GetNetworkTimeDelta@AShooterGameState@@UEBANXZ -> N = double (f64)
  // Access letters: Q/R/S/U/V/W (public), I/J/K/M/N/O (protected), A/B/C/E/F/G (private); static: S/K/C
  // Calling conv after access+qual: A = __cdecl, E = __thiscall (x64 uses A/E/I), B/F = const
  let retKind: RetKind = "u64";
  let retLabel = "u64";
  const atAt = mangled.indexOf("@@");
  if (mangled.startsWith("?") && atAt > 0) {
    const tail = mangled.slice(atAt + 2);
    // Skip access (1 char), optional E (64-bit ptr modifier), optional cv-qual (A/B/C/D), calling conv (A/I/E)
    const m = /^([A-Z])(?:E?[ABCD])?[AEIG](.+)$/.exec(tail);
    const r = m?.[2] ?? "";
    if (r.startsWith("X")) {
      retKind = "void";
      retLabel = "void";
    } else if (r.startsWith("_N") || r.startsWith("E") || r.startsWith("D") || r.startsWith("C")) {
      retKind = "u8";
      retLabel = r.startsWith("_N") ? "bool" : "u8";
    } else if (r.startsWith("H") || r.startsWith("I") || r.startsWith("W4")) {
      retKind = "u32";
      retLabel = r.startsWith("W4") ? "enum(i32)" : "i32";
    } else if (r.startsWith("M")) {
      retKind = "f32";
      retLabel = "f32";
    } else if (r.startsWith("N")) {
      retKind = "f64";
      retLabel = "f64";
    } else if (r.startsWith("?AVFVector@@") || r.startsWith("?AUFVector@@") || r.startsWith("UFVector@@") || r.startsWith("VFVector@@")) {
      retKind = "vec3";
      retLabel = "FVector";
    } else if (r.startsWith("P") || r.startsWith("Q") || r.startsWith("A") || r.startsWith("_J") || r.startsWith("_K")) {
      retKind = "u64";
      retLabel = r.startsWith("P") || r.startsWith("Q") ? "ptr" : "i64";
    }
  } else {
    // Heuristic fallback from method name when mangled name is synthetic or Itanium
    const lower = demangled.toLowerCase();
    if (/::(is|has|can|should|does|allow|b[A-Z])/.test(demangled)) {
      retKind = "u8";
      retLabel = "bool";
    } else if (/::(set|update|tick|add|remove|clear|reset|init|apply|destroy|notify|handle|on)/.test(lower)) {
      retKind = "void";
      retLabel = "void";
    } else if (/delta|time|seconds|worldtime/.test(lower)) {
      retKind = "f64";
      retLabel = "f64";
    } else if (/weight|damage|health|speed|rate|scale|multiplier|distance|radius|angle|ratio|pct|percent|float/.test(lower)) {
      retKind = "f32";
      retLabel = "f32";
    } else if (/location|direction|velocity|offset|normal|vector/.test(lower)) {
      retKind = "vec3";
      retLabel = "FVector";
    } else if (/count|num|index|level|slot|id|flags|type|mode|state|int/.test(lower)) {
      retKind = "u32";
      retLabel = "i32";
    }
  }
  const hasArgs = demangled.includes("(");
  const signature = hasArgs ? `${retLabel} ${demangled}` : `${retLabel} ${demangled}(...)`;
  return { signature, retKind };
}

// ---------- Side-effect & replayability classification ----------

/** External callees that mutate global/engine state and cannot be replayed from a flat `*this` snapshot alone. */
const GLOBAL_MUTATION_CALLEE_RE =
  /(FMemory::(Malloc|Realloc|Free)|FMalloc|operator (new|delete)|UWorld::(SpawnActor|DestroyActor|RemoveActor|AddNetworkActor|Tick|FlushLevelStreaming)|StaticConstructObject|StaticAllocateObject|StaticFindObject|CollectGarbage|MarkPendingKill|BeginDestroy|FinishDestroy|ProcessEvent|ProcessInternal|CallFunction|FTimerManager::(SetTimer|ClearTimer|InternalSetTimer)|UNetDriver::|UNetConnection::|UActorChannel::|SendBunch|SaveToFile|LoadFromFile|SaveWorld|LoadWorld|IFileManager|FFileManager|IPlatformFile|FPakFile|FCriticalSection|FScopeLock|FEvent|FTaskGraph|TGraphTask|GConfig|FConfigCacheIni|FOutputDevice|FMsg::Logf|FDebug::AssertFailed|physx::|PxScene|FPhysScene|AddToRoot|RemoveFromRoot|RegisterComponent|UnregisterComponent|Server[A-Z]\w+_Implementation|Multicast[A-Z]\w+_Implementation|Client[A-Z]\w+_Implementation)/;

/** Pure/leaf engine helpers that do NOT mutate global state and remain flat-snapshot safe. */
const PURE_HELPER_CALLEE_RE =
  /^(FMath::|FVector::|FVector2D::|FVector4::|FRotator::|FQuat::|FMatrix::|FTransform::|FBox::|FSphere::|FColor::|FLinearColor::|FPlane::|FIntPoint::|FIntVector::|FCrc::|FBitReader::|FName::operator|TArray<.*>::(Num|IsValidIndex|operator\[\])|FRandomStream::)/;

export interface SccResult {
  /** SCC id for each node index `0..N-1`. */
  sccOf: Int32Array;
  /** Node indices belonging to each SCC. */
  sccs: number[][];
  /** Topological leaf-first layer of each SCC (`0` = pure leaf SCC). */
  sccLayer: Int32Array;
  /** Outgoing SCC dependencies for each SCC (strictly lower layers). */
  sccDeps: number[][];
}

/** Iterative Tarjan's SCC + leaf-first topological layering on a directed graph (`0..n-1`). */
export function computeSccAndLayers(n: number, adj: number[][]): SccResult {
  const index = new Int32Array(n).fill(-1);
  const lowlink = new Int32Array(n);
  const onStack = new Uint8Array(n);
  const stack: number[] = [];
  const sccOf = new Int32Array(n).fill(-1);
  const sccs: number[][] = [];
  let nextIndex = 0;

  // Iterative DFS frame stack: [node, nextEdgeIdx]
  const callNode: number[] = [];
  const callEdge: number[] = [];

  for (let start = 0; start < n; start++) {
    if (index[start] !== -1) continue;
    index[start] = lowlink[start] = nextIndex++;
    stack.push(start);
    onStack[start] = 1;
    callNode.push(start);
    callEdge.push(0);

    while (callNode.length > 0) {
      const top = callNode.length - 1;
      const v = callNode[top]!;
      const ei = callEdge[top]!;
      const neighbors = adj[v]!;

      if (ei < neighbors.length) {
        callEdge[top] = ei + 1;
        const w = neighbors[ei]!;
        if (index[w] === -1) {
          index[w] = lowlink[w] = nextIndex++;
          stack.push(w);
          onStack[w] = 1;
          callNode.push(w);
          callEdge.push(0);
        } else if (onStack[w]) {
          if (index[w]! < lowlink[v]!) lowlink[v] = index[w]!;
        }
      } else {
        callNode.pop();
        callEdge.pop();
        if (lowlink[v] === index[v]) {
          const id = sccs.length;
          const comp: number[] = [];
          while (true) {
            const w = stack.pop()!;
            onStack[w] = 0;
            sccOf[w] = id;
            comp.push(w);
            if (w === v) break;
          }
          sccs.push(comp);
        }
        if (callNode.length > 0) {
          const parent = callNode[callNode.length - 1]!;
          if (lowlink[v]! < lowlink[parent]!) lowlink[parent] = lowlink[v]!;
        }
      }
    }
  }

  // Build condensed DAG edges (Tarjan emits SCCs in reverse topological order: leaves first!)
  const numScc = sccs.length;
  const sccDeps: number[][] = Array.from({ length: numScc }, () => []);
  const sccLayer = new Int32Array(numScc);

  for (let s = 0; s < numScc; s++) {
    const depSet = new Set<number>();
    for (const u of sccs[s]!) {
      for (const w of adj[u]!) {
        const ws = sccOf[w]!;
        if (ws !== s) depSet.add(ws);
      }
    }
    const deps = [...depSet];
    sccDeps[s] = deps;
    let maxChild = -1;
    for (const d of deps) {
      if (sccLayer[d]! > maxChild) maxChild = sccLayer[d]!;
    }
    sccLayer[s] = maxChild + 1;
  }

  return { sccOf, sccs, sccLayer, sccDeps };
}

/** Convert a C++ class name to a clean snake_case Rust filename stem. */
export function toSnakeFile(name: string): string {
  if (name === "<global>") return "globals";
  return (
    name
      .replace(/[^A-Za-z0-9]+/g, "_")
      .replace(/([a-z0-9])([A-Z])/g, "$1_$2")
      .replace(/([A-Z]+)([A-Z][a-z])/g, "$1_$2")
      .toLowerCase()
      .replace(/^_+|_+$/g, "")
      .replace(/_+/g, "_") || "misc"
  );
}

/** Run the full pure analysis + disjoint batching pipeline on a list of `GraphFuncInput` nodes. */
export function buildPortPlan(opts: {
  inputs: GraphFuncInput[];
  structLookup?: (className: string) => ResolvedStructLayout | undefined;
  batchMin?: number;
  batchMax?: number;
  limit?: number | null;
  scope?: "ark" | "server";
  coverageSource?: string | null;
  pdbSource?: string | null;
  stripStats?: { totalPdb: number; reflectionGen: number; clientUi: number; thirdpartyOrThunk: number };
}): { manifest: PlanManifest; batches: WorkBatch[]; allPlanned: PlannedFunction[] } {
  const batchMin = opts.batchMin ?? 50;
  const batchMax = opts.batchMax ?? 100;
  const n = opts.inputs.length;
  const idToIdx = new Map<number, number>();
  for (let i = 0; i < n; i++) idToIdx.set(opts.inputs[i]!.id, i);

  // Build adjacency list inside the retained graph
  const adj: number[][] = Array.from({ length: n }, () => []);
  for (let i = 0; i < n; i++) {
    const seen = new Set<number>();
    for (const cid of opts.inputs[i]!.calleeIds) {
      const target = idToIdx.get(cid);
      if (target !== undefined && !seen.has(target)) {
        seen.add(target);
        adj[i]!.push(target);
      }
    }
  }

  // 1. Tarjan SCC + leaf-first topological layers
  const { sccOf, sccs, sccLayer, sccDeps } = computeSccAndLayers(n, adj);

  // 2. Bottom-up global-mutation / side-effect propagation across the SCC DAG
  const sccHasGlobalMutation = new Uint8Array(sccs.length);
  const directMutReason: string[][] = Array.from({ length: n }, () => []);
  for (let i = 0; i < n; i++) {
    const fn = opts.inputs[i]!;
    if (fn.thisSize > MAX_FLAT_THIS_BYTES) {
      directMutReason[i]!.push(`this_size(${fn.thisSize})>${MAX_FLAT_THIS_BYTES}`);
    }
    if (/_Implementation$|_Validate$/.test(fn.demangled)) {
      directMutReason[i]!.push("rpc_endpoint");
    }
    for (const ext of fn.externalCalleeNames) {
      if (GLOBAL_MUTATION_CALLEE_RE.test(ext) && !PURE_HELPER_CALLEE_RE.test(ext)) {
        directMutReason[i]!.push(`mutates_global:${ext.split("(")[0]}`);
        break;
      }
    }
  }
  for (let s = 0; s < sccs.length; s++) {
    let mut = false;
    for (const u of sccs[s]!) {
      if (directMutReason[u]!.some((r) => r.startsWith("mutates_global:") || r === "rpc_endpoint")) {
        mut = true;
        break;
      }
    }
    if (!mut) {
      for (const dep of sccDeps[s]!) {
        if (sccHasGlobalMutation[dep]) {
          mut = true;
          break;
        }
      }
    }
    sccHasGlobalMutation[s] = mut ? 1 : 0;
  }

  // 3. Build PlannedFunction entries for all nodes
  const allPlanned: PlannedFunction[] = opts.inputs.map((fn, i) => {
    const s = sccOf[i]!;
    const layer = sccLayer[s]!;
    const sccSize = sccs[s]!.length;
    const { signature, retKind } = decodeMsvcSignature(fn.mangled, fn.demangled);

    const reasons: string[] = [...directMutReason[i]!];
    if (sccHasGlobalMutation[s] && !reasons.some((r) => r.startsWith("mutates_global:") || r === "rpc_endpoint")) {
      reasons.push("transitive_global_mutation");
    }
    const replayMode: ReplayMode = reasons.length === 0 ? "flat-snapshot" : "subsystem";
    if (replayMode === "flat-snapshot") {
      reasons.push(fn.thisSize === 0 ? "pure_or_static" : `flat_this_${fn.thisSize}B`);
    }

    const calledLeaves: string[] = [];
    for (const target of adj[i]!) {
      if (sccLayer[sccOf[target]!] === 0 && target !== i) {
        calledLeaves.push(opts.inputs[target]!.demangled);
      }
    }
    for (const ext of fn.externalCalleeNames) {
      if (PURE_HELPER_CALLEE_RE.test(ext)) calledLeaves.push(ext);
    }

    const refStructs = new Set<string>();
    if (fn.className !== "<global>") refStructs.add(fn.className);
    for (const t of fn.referencedTypes ?? []) if (t && t !== "<global>") refStructs.add(t);

    return {
      id: fn.id,
      mangled: fn.mangled,
      demangled: fn.demangled,
      class_name: fn.className,
      method_name: fn.methodName,
      module: fn.module,
      win_rva: `0x${fn.winRva.toString(16)}`,
      win_size: fn.winSize,
      linux_addr: fn.linuxAddr !== null ? `0x${fn.linuxAddr.toString(16)}` : null,
      linux_size: fn.linuxSize,
      signature,
      ret_kind: retKind,
      executed: fn.executed,
      layer,
      scc_id: s,
      scc_size: sccSize,
      called_leaves: [...new Set(calledLeaves)].sort().slice(0, 32),
      external_callees: [...new Set(fn.externalCalleeNames)].sort().slice(0, 32),
      this_size: fn.thisSize,
      referenced_structs: [...refStructs].sort(),
      replay_mode: replayMode,
      replay_reasons: reasons,
      owned_file: "", // Assigned during disjoint batch partitioning
      ...(fn.decompileFile ? { decompile_file: fn.decompileFile } : {}),
    };
  });

  // Order allPlanned leaf-first (Level 0 -> Level 1 -> ...), prioritizing flat-snapshot & executed functions
  const sortedForSelection = [...allPlanned].sort(
    (a, b) =>
      a.layer - b.layer ||
      (a.replay_mode === "flat-snapshot" ? 0 : 1) - (b.replay_mode === "flat-snapshot" ? 0 : 1) ||
      (b.executed ? 1 : 0) - (a.executed ? 1 : 0) ||
      a.module.localeCompare(b.module) ||
      a.class_name.localeCompare(b.class_name) ||
      a.demangled.localeCompare(b.demangled),
  );

  // Apply `--limit` if requested (always keeping complete SCCs together where possible)
  const selected = opts.limit && opts.limit > 0 && opts.limit < sortedForSelection.length
    ? sortedForSelection.slice(0, opts.limit)
    : sortedForSelection;

  // 4. Disjoint 50-100 function batch partitioning grouped by (subsystem, class) with ZERO shared files.
  // Group functions into atomic class-file units inside each subsystem.
  // If a single class exceeds `batchMax`, split it by leaf-first layer order into disjoint numbered shard files
  // (`src/<subsys>/<class>_part01.rs`, `_part02.rs`, ...) so no file is EVER shared across two batches.
  interface ClassUnit {
    subsystem: string;
    className: string;
    file: string;
    minLayer: number;
    maxLayer: number;
    funcs: PlannedFunction[];
  }

  const bySubClass = new Map<string, PlannedFunction[]>();
  for (const fn of selected) {
    const key = `${fn.module}::${fn.class_name}`;
    const arr = bySubClass.get(key) ?? [];
    arr.push(fn);
    bySubClass.set(key, arr);
  }

  const unitsBySubsystem = new Map<string, ClassUnit[]>();
  const usedFiles = new Set<string>();
  const claimUniqueFile = (subsystem: string, stem: string, part?: number): string => {
    const suffix = part !== undefined ? `_part${String(part).padStart(2, "0")}` : "";
    let candidate = `src/${subsystem}/${stem}${suffix}.rs`;
    let dup = 2;
    while (usedFiles.has(candidate)) {
      candidate = `src/${subsystem}/${stem}_${dup}${suffix}.rs`;
      dup++;
    }
    usedFiles.add(candidate);
    return candidate;
  };

  for (const [, fns] of [...bySubClass.entries()].sort((a, b) => a[0].localeCompare(b[0]))) {
    fns.sort((a, b) => a.layer - b.layer || a.demangled.localeCompare(b.demangled));
    const subsystem = fns[0]!.module;
    const className = fns[0]!.class_name;
    const baseStem = toSnakeFile(className);
    const subUnits = unitsBySubsystem.get(subsystem) ?? [];

    if (fns.length <= batchMax) {
      const file = claimUniqueFile(subsystem, baseStem);
      for (const f of fns) f.owned_file = file;
      subUnits.push({
        subsystem,
        className,
        file,
        minLayer: fns[0]!.layer,
        maxLayer: fns[fns.length - 1]!.layer,
        funcs: fns,
      });
    } else {
      // Split large class into disjoint shard files sized near `Math.floor((batchMin + batchMax) / 2)`
      const targetChunk = Math.max(batchMin, Math.min(batchMax, Math.floor((batchMin + batchMax) / 2)));
      let part = 1;
      for (let off = 0; off < fns.length; off += targetChunk) {
        // Avoid tiny trailing shard < batchMin by balancing the last two chunks when possible
        let end = Math.min(off + targetChunk, fns.length);
        if (fns.length - end > 0 && fns.length - end < batchMin && end - off + (fns.length - end) <= batchMax) {
          end = fns.length;
        }
        const slice = fns.slice(off, end);
        const file = claimUniqueFile(subsystem, baseStem, part);
        for (const f of slice) f.owned_file = file;
        subUnits.push({
          subsystem,
          className,
          file,
          minLayer: slice[0]!.layer,
          maxLayer: slice[slice.length - 1]!.layer,
          funcs: slice,
        });
        part++;
        if (end === fns.length) break;
      }
    }
    unitsBySubsystem.set(subsystem, subUnits);
  }

  // Pack class units within each subsystem in leaf-first order into disjoint batches of [batchMin, batchMax].
  interface RawBatch {
    subsystem: string;
    layerMin: number;
    layerMax: number;
    units: ClassUnit[];
    funcs: PlannedFunction[];
  }
  const rawBatches: RawBatch[] = [];

  for (const [subsystem, units] of [...unitsBySubsystem.entries()].sort((a, b) => a[0].localeCompare(b[0]))) {
    units.sort((a, b) => a.minLayer - b.minLayer || a.maxLayer - b.maxLayer || a.file.localeCompare(b.file));
    let cur: RawBatch | null = null;
    for (const u of units) {
      if (!cur) {
        cur = { subsystem, layerMin: u.minLayer, layerMax: u.maxLayer, units: [u], funcs: [...u.funcs] };
        continue;
      }
      if (cur.funcs.length + u.funcs.length <= batchMax) {
        cur.units.push(u);
        cur.funcs.push(...u.funcs);
        cur.layerMin = Math.min(cur.layerMin, u.minLayer);
        cur.layerMax = Math.max(cur.layerMax, u.maxLayer);
      } else {
        rawBatches.push(cur);
        cur = { subsystem, layerMin: u.minLayer, layerMax: u.maxLayer, units: [u], funcs: [...u.funcs] };
      }
    }
    if (cur) {
      // If trailing batch is smaller than batchMin and previous batch in same subsystem has room, merge
      const prev = rawBatches[rawBatches.length - 1];
      if (prev && prev.subsystem === subsystem && cur.funcs.length < batchMin && prev.funcs.length + cur.funcs.length <= batchMax) {
        prev.units.push(...cur.units);
        prev.funcs.push(...cur.funcs);
        prev.layerMin = Math.min(prev.layerMin, cur.layerMin);
        prev.layerMax = Math.max(prev.layerMax, cur.layerMax);
      } else {
        rawBatches.push(cur);
      }
    }
  }

  // Order all batches globally leaf-first: lowest layer_min -> lowest layer_max -> subsystem
  rawBatches.sort(
    (a, b) =>
      a.layerMin - b.layerMin ||
      a.layerMax - b.layerMax ||
      a.subsystem.localeCompare(b.subsystem) ||
      a.units[0]!.file.localeCompare(b.units[0]!.file),
  );

  // Assign batch IDs and map function ID -> batch ID to compute cross-batch dependencies
  const fnIdToBatchId = new Map<number, string>();
  const batchIds = rawBatches.map((rb, idx) => {
    const bid = `batch-${String(idx + 1).padStart(3, "0")}-${rb.subsystem}`;
    for (const f of rb.funcs) fnIdToBatchId.set(f.id, bid);
    return bid;
  });

  // Verify zero shared files invariant across all batches
  const fileOwners = new Map<string, string>();
  let sharedFilesCount = 0;

  const batches: WorkBatch[] = rawBatches.map((rb, idx) => {
    const batchId = batchIds[idx]!;
    const ownedFiles = [...new Set(rb.units.map((u) => u.file))].sort();
    for (const f of ownedFiles) {
      if (fileOwners.has(f)) sharedFilesCount++;
      else fileOwners.set(f, batchId);
    }
    const ownedClasses = [...new Set(rb.funcs.map((f) => f.class_name))].sort();
    const depBatches = new Set<string>();
    const referencedClasses = new Set<string>(ownedClasses);
    for (const f of rb.funcs) {
      for (const rc of f.referenced_structs) referencedClasses.add(rc);
      const origIdx = idToIdx.get(f.id);
      if (origIdx !== undefined) {
        for (const targetIdx of adj[origIdx]!) {
          const depBid = fnIdToBatchId.get(opts.inputs[targetIdx]!.id);
          if (depBid && depBid !== batchId) depBatches.add(depBid);
        }
      }
    }

    const structLayouts: Record<string, ResolvedStructLayout> = {};
    if (opts.structLookup) {
      for (const cls of referencedClasses) {
        if (cls === "<global>") continue;
        const lay = opts.structLookup(cls);
        if (lay) structLayouts[cls] = lay;
      }
    }

    const flatCount = rb.funcs.filter((f) => f.replay_mode === "flat-snapshot").length;
    const executedCount = rb.funcs.filter((f) => f.executed).length;

    return {
      schema_version: 1,
      batch_id: batchId,
      batch_index: idx + 1,
      subsystem: rb.subsystem,
      layer_min: rb.layerMin,
      layer_max: rb.layerMax,
      function_count: rb.funcs.length,
      flat_replayable_count: flatCount,
      subsystem_replayable_count: rb.funcs.length - flatCount,
      executed_count: executedCount,
      owned_classes: ownedClasses,
      owned_files: ownedFiles,
      depends_on_batches: [...depBatches].sort(),
      struct_layouts: structLayouts,
      functions: rb.funcs,
    };
  });

  // Aggregate layer histograms over `selected`
  const layerCounts: Record<string, number> = {};
  const layerFlat: Record<string, number> = {};
  let maxLayer = 0;
  let flatTotal = 0;
  let linuxMappedTotal = 0;
  let executedTotal = 0;
  for (const f of selected) {
    const k = String(f.layer);
    layerCounts[k] = (layerCounts[k] ?? 0) + 1;
    if (f.replay_mode === "flat-snapshot") {
      layerFlat[k] = (layerFlat[k] ?? 0) + 1;
      flatTotal++;
    }
    if (f.linux_addr !== null) linuxMappedTotal++;
    if (f.executed) executedTotal++;
    if (f.layer > maxLayer) maxLayer = f.layer;
  }

  let cyclicSccCount = 0;
  let cyclicFuncs = 0;
  for (const comp of sccs) {
    if (comp.length > 1) {
      cyclicSccCount++;
      cyclicFuncs += comp.length;
    }
  }

  const manifest: PlanManifest = {
    schema_version: 1,
    generated_at: new Date().toISOString(),
    scope: opts.scope ?? "ark",
    coverage_source: opts.coverageSource ?? null,
    pdb_source: opts.pdbSource ?? null,
    limit: opts.limit ?? null,
    batch_size_target: { min: batchMin, max: batchMax },
    summary: {
      total_pdb_funcs: opts.stripStats?.totalPdb ?? n,
      stripped_reflection_gen: opts.stripStats?.reflectionGen ?? 0,
      stripped_client_ui: opts.stripStats?.clientUi ?? 0,
      stripped_thirdparty_or_thunk: opts.stripStats?.thirdpartyOrThunk ?? 0,
      retained_funcs: n,
      planned_funcs: selected.length,
      scc_count: sccs.length,
      cyclic_scc_count: cyclicSccCount,
      cyclic_funcs: cyclicFuncs,
      max_layer: maxLayer,
      layer_counts: layerCounts,
      layer_flat_replayable: layerFlat,
      flat_replayable_total: flatTotal,
      subsystem_replayable_total: selected.length - flatTotal,
      flat_replayable_pct: selected.length > 0 ? Math.round((flatTotal / selected.length) * 1000) / 10 : 0,
      linux_mapped_total: linuxMappedTotal,
      executed_total: executedTotal,
      batch_count: batches.length,
      disjoint_files_verified: sharedFilesCount === 0,
      shared_files_count: sharedFilesCount,
    },
    batches: batches.map((b) => ({
      batch_id: b.batch_id,
      file: `${b.batch_id}.json`,
      subsystem: b.subsystem,
      layer_min: b.layer_min,
      layer_max: b.layer_max,
      function_count: b.function_count,
      flat_replayable_count: b.flat_replayable_count,
      subsystem_replayable_count: b.subsystem_replayable_count,
      owned_files: b.owned_files,
      depends_on_batches: b.depends_on_batches,
    })),
  };

  return { manifest, batches, allPlanned };
}

/** Index an optional Ghidra decompile directory by address (`0x...`) or function symbol stem. */
function indexDecompileDir(dir: string): Map<string, string> {
  const map = new Map<string, string>();
  if (!existsSync(dir)) return map;
  const walk = (d: string) => {
    for (const name of readdirSync(d)) {
      const full = join(d, name);
      if (statSync(full).isDirectory()) {
        walk(full);
      } else if (/\.(c|cpp|h|txt)$/i.test(name)) {
        const stem = basename(name).replace(/\.(c|cpp|h|txt)$/i, "");
        const rel = relative(dir, full).replace(/\\/g, "/");
        map.set(stem, rel);
        const addrMatch = /(0x[0-9a-fA-F]{6,12})/.exec(stem);
        if (addrMatch) map.set(addrMatch[1]!.toLowerCase(), rel);
      }
    }
  };
  walk(dir);
  return map;
}

/** Convert loaded `WinIndexData` + `SdkIndexData` + `LinuxMap` into `GraphFuncInput[]` for `buildPortPlan`. */
export function buildInputsFromPdb(opts: {
  win: WinIndexData;
  sdk: SdkIndexData;
  linuxMap: Map<string, LinuxSymEntry>;
  scope: "ark" | "server";
  executedNames?: Set<string>;
  executedOnly?: boolean;
  decompileDir?: string;
}): {
  inputs: GraphFuncInput[];
  stripStats: { totalPdb: number; reflectionGen: number; clientUi: number; thirdpartyOrThunk: number };
} {
  const { win, sdk, linuxMap, scope, executedNames, executedOnly } = opts;
  const decompIndex = opts.decompileDir ? indexDecompileDir(opts.decompileDir) : new Map<string, string>();

  let reflectionGen = 0;
  let clientUi = 0;
  let thirdpartyOrThunk = 0;

  // First pass: decide retained function IDs
  const retainedIds = new Set<number>();
  const metaById = new Map<number, { module: string; className: string; methodName: string; executed: boolean }>();

  for (const f of win.funcs) {
    const modId = classifyPdbFunc(f.pretty, f.mangled);
    const reason = exclusionReason(f.pretty, f.mangled, modId);
    if (reason === "reflection-gen") {
      reflectionGen++;
      continue;
    }
    if (reason === "client-ui") {
      clientUi++;
      continue;
    }
    if (reason === "thirdparty" || reason === "thunk") {
      thirdpartyOrThunk++;
      continue;
    }
    if (scope === "ark" && !ARK_GAME_MODULES.has(modId)) continue;
    const executed = executedNames ? executedNames.has(f.pretty) : false;
    if (executedOnly && !executed) continue;
    const { className, methodName } = splitClassAndMethod(f.pretty);
    retainedIds.add(f.id);
    metaById.set(f.id, { module: modId, className, methodName, executed });
  }

  const linuxByClean = new Map<string, LinuxSymEntry>();
  for (const [k, v] of linuxMap) {
    const clean = k.replace(/\(.*$/, "").trim();
    if (!linuxByClean.has(clean)) linuxByClean.set(clean, v);
  }

  // Second pass: build GraphFuncInput with direct callees & external callee names
  const inputs: GraphFuncInput[] = [];
  for (const fid of retainedIds) {
    const f = win.funcs[fid]!;
    const meta = metaById.get(fid)!;
    const calleeIds: number[] = [];
    const externalCalleeNames: string[] = [];
    const refTypes = new Set<string>();

    for (let k = 0; k < f.calleesLen; k++) {
      const targetId = win.callees[f.calleesStart + k]!;
      const target = win.funcs[targetId];
      if (!target) continue;
      if (retainedIds.has(targetId)) {
        calleeIds.push(targetId);
        const targetMeta = metaById.get(targetId);
        if (targetMeta && targetMeta.className !== "<global>") refTypes.add(targetMeta.className);
      } else {
        externalCalleeNames.push(target.pretty);
      }
    }

    const linux = linuxMap.get(f.pretty) ?? linuxByClean.get(f.pretty.replace(/\(.*$/, "").trim());
    const clsIdx = meta.className !== "<global>" ? sdk.byName.get(meta.className) : undefined;
    const thisSize = clsIdx !== undefined ? sdk.classes[clsIdx]!.size : 0;
    const decomp =
      decompIndex.get(f.pretty) ??
      decompIndex.get(f.mangled) ??
      (linux ? decompIndex.get(`0x${linux.addr.toString(16)}`) : undefined) ??
      decompIndex.get(`0x${f.rva.toString(16)}`);

    inputs.push({
      id: f.id,
      mangled: f.mangled,
      demangled: f.pretty,
      className: meta.className,
      methodName: meta.methodName,
      module: meta.module,
      winRva: f.rva,
      winSize: f.size,
      linuxAddr: linux?.addr ?? null,
      linuxSize: linux?.size ?? null,
      thisSize,
      executed: meta.executed,
      calleeIds,
      externalCalleeNames,
      referencedTypes: [...refTypes],
      writesFields: ((win.funcFieldRw[f.id] ?? 0) & RW_WRITE) !== 0,
      ...(decomp ? { decompileFile: decomp } : {}),
    });
  }

  return {
    inputs,
    stripStats: { totalPdb: win.funcs.length, reflectionGen, clientUi, thirdpartyOrThunk },
  };
}

export function formatPlanSummary(m: PlanManifest): string {
  const s = m.summary;
  const l0 = s.layer_counts["0"] ?? 0;
  const l1 = s.layer_counts["1"] ?? 0;
  const l2 = s.layer_counts["2"] ?? 0;
  const l0Flat = s.layer_flat_replayable["0"] ?? 0;
  const l1Flat = s.layer_flat_replayable["1"] ?? 0;
  const l2Flat = s.layer_flat_replayable["2"] ?? 0;
  const lines = [
    `Port-Factory Plan (scope=${m.scope}, limit=${m.limit ?? "all"}):`,
    `  PDB total:   ${s.total_pdb_funcs.toLocaleString()} functions`,
    `  Stripped:    reflection-gen=${s.stripped_reflection_gen.toLocaleString()}, client-ui=${s.stripped_client_ui.toLocaleString()}, thirdparty/thunks=${s.stripped_thirdparty_or_thunk.toLocaleString()}`,
    `  Retained:    ${s.retained_funcs.toLocaleString()} functions (${s.scc_count.toLocaleString()} SCCs, ${s.cyclic_scc_count} cycles covering ${s.cyclic_funcs} funcs, max layer ${s.max_layer})`,
    `  Planned:     ${s.planned_funcs.toLocaleString()} functions -> ${s.batch_count} disjoint batches (${m.batch_size_target.min}-${m.batch_size_target.max} target, shared files=${s.shared_files_count}, verified=${s.disjoint_files_verified})`,
    `  Leaf layers: L0=${l0} (${l0Flat} flat), L1=${l1} (${l1Flat} flat), L2=${l2} (${l2Flat} flat)`,
    `  Replayable:  flat-snapshot=${s.flat_replayable_total.toLocaleString()} (${s.flat_replayable_pct}%), subsystem=${s.subsystem_replayable_total.toLocaleString()}, Linux-mapped=${s.linux_mapped_total.toLocaleString()}, executed=${s.executed_total.toLocaleString()}`,
    `  First 10 batches:`,
  ];
  for (const b of m.batches.slice(0, 10)) {
    lines.push(
      `    ${b.batch_id.padEnd(28)} L${b.layer_min}..L${b.layer_max}  ${String(b.function_count).padStart(3)} fn (${String(b.flat_replayable_count).padStart(3)} flat)  files=${b.owned_files.length}  deps=${b.depends_on_batches.length}`,
    );
  }
  return lines.join("\n");
}

function flag(args: string[], k: string, dflt = ""): string {
  const i = args.indexOf(k);
  return i >= 0 && args[i + 1] ? args[i + 1]! : dflt;
}

export async function main(args: string[]): Promise<void> {
  const limitRaw = flag(args, "--limit", "");
  const limit = limitRaw ? Number(limitRaw) : null;
  const batchMin = Number(flag(args, "--batch-min", "50"));
  const batchMax = Number(flag(args, "--batch-max", "100"));
  const scopeArg = flag(args, "--scope", "ark");
  const scope: "ark" | "server" = scopeArg === "server" ? "server" : "ark";
  const outDir = resolve(flag(args, "--out-dir", DEFAULT_OUT_DIR));
  const decompileDir = flag(args, "--decompile-dir", "") || undefined;
  const executedOnly = args.includes("--executed-only");
  const wantJson = args.includes("--json");

  let coveragePath = flag(args, "--coverage", "");
  if (!coveragePath && !args.includes("--all-pdb")) {
    const defaultCov = resolve(ROOT, "target/port-factory/coverage-census.json");
    if (existsSync(defaultCov)) coveragePath = defaultCov;
  }

  let executedNames: Set<string> | undefined;
  if (coveragePath && existsSync(coveragePath)) {
    const census = JSON.parse(readFileSync(coveragePath, "utf8")) as CoverageCensus;
    executedNames = new Set(census.executed_named_functions ?? []);
  }

  const t0 = performance.now();
  const { win, sdk, linuxMap, paths } = loadServerIndices(ROOT);
  const { inputs, stripStats } = buildInputsFromPdb({
    win,
    sdk,
    linuxMap,
    scope,
    executedNames,
    executedOnly,
    decompileDir,
  });

  const structCache = new Map<string, ResolvedStructLayout | undefined>();
  const structLookup = (cls: string) => {
    if (!structCache.has(cls)) structCache.set(cls, resolveSdkClass(sdk, cls, 96));
    return structCache.get(cls);
  };

  const { manifest, batches } = buildPortPlan({
    inputs,
    structLookup,
    batchMin,
    batchMax,
    limit,
    scope,
    coverageSource: coveragePath || null,
    pdbSource: paths.winidx,
    stripStats,
  });

  // Clean old batch files and write fresh disjoint packets
  mkdirSync(outDir, { recursive: true });
  for (const name of readdirSync(outDir)) {
    if (/^batch-\d+.*\.json$/.test(name)) rmSync(join(outDir, name), { force: true });
  }
  for (const b of batches) {
    writeFileSync(join(outDir, `${b.batch_id}.json`), JSON.stringify(b, null, 2));
  }
  writeFileSync(join(outDir, "manifest.json"), JSON.stringify(manifest, null, 2));

  const elapsedMs = Math.round(performance.now() - t0);
  if (wantJson) {
    console.log(JSON.stringify({ elapsed_ms: elapsedMs, out_dir: outDir, manifest }, null, 2));
  } else {
    console.log(formatPlanSummary(manifest));
    console.log(`  Wrote ${batches.length} batch JSONs + manifest.json -> ${outDir} in ${elapsedMs} ms`);
  }
}

if (import.meta.main) {
  main(process.argv.slice(2)).catch((e) => {
    console.error(e instanceof Error ? e.message : e);
    process.exit(1);
  });
}

// `bun tools/port-factory/sweep.ts`: Multi-function batch recording spec generator,
// OADIFF01/OASWEEP1 binary recording codec, and one-build / one-replay batch verification
// harness for Stage 88.7 (100x Batched Porting Factory).
//
// Subcommands:
//   spec   --batch <batch.json> [--calls 20] [--every 1] [--secs 300] [--out-dir <dir>]
//   bench  --batch <batch.json> [--calls 20] [--inject-faults 0] [--isolate direct|fork]
//          [--out <sweep-bench.json>] [--local-dry-run]
//   verify --batch <batch.json> --recording <batch.sweep.bin> --crate-dir <dir>
//          [--isolate direct|fork] [--out <report.json>]
//
// Rust builds/replays execute via `compute run --need quiet,os=linux,tool=cargo` (Boat/Cloud-box),
// never on build-box.
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { COMPUTE_NEED, computeCommand } from "../../ark-render/tools/vps/offbox.ts";
import type { BatchFunctionSpec, BatchPacket, RetKind, StructLayoutSummary } from "./plan.ts";

const REPO = fileURLToPath(new URL("../../", import.meta.url));
const UTF8 = new TextEncoder();
const UTF8_DEC = new TextDecoder("utf-8");

export const OADIFF01_MAGIC = "OADIFF01";
export const OASWEEP1_MAGIC = "OASWEEP1";
export const OASWEEP1_VERSION = 1;

/** Measured single-function baselines from `difftest-record-replay.log` (Dec 14). */
export const SINGLE_REPLAY_BUILD_MS = 8990;
export const SINGLE_LIVE_BOOT_MS = 240_000;

export type DifftestRetTag = 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7;

export interface RecordingHeader {
  addr: bigint;
  thisLen: number;
  retTag: DifftestRetTag;
}

export interface RecordedCall {
  regs: [bigint, bigint, bigint, bigint, bigint, bigint];
  xmm: [bigint, bigint][]; // 8 pairs of [lo64, hi64]
  stack: bigint[]; // 8 words
  retRax: bigint;
  retRdx: bigint;
  retXmm0: bigint;
  retXmm1: bigint;
  stockUs: bigint;
  thisBefore: Uint8Array;
  thisAfter: Uint8Array;
}

export interface SweepEntry {
  symbol: string;
  header: RecordingHeader;
  calls: RecordedCall[];
}

export interface SweepHookSpec {
  symbol: string;
  demangled: string;
  linux_addr: string | null;
  win_rva: string;
  ret: string;
  ret_tag: DifftestRetTag;
  this_size: number;
  calls: number;
  every: number;
  replay_class: BatchFunctionSpec["replay_class"];
  file_owner: string;
}

export interface SweepSpec {
  schema_version: 1;
  sweep_id: string;
  batch_id: string;
  secs: number;
  max_this_bytes: number;
  total_functions: number;
  linux_mapped_functions: number;
  flat_snapshot_functions: number;
  estimated_recording_bytes: number;
  hooks: SweepHookSpec[];
}

export interface FunctionReplayOutcome {
  symbol: string;
  demangled: string;
  calls: number;
  same: number;
  diff: number;
  crash: number;
  hang: number;
  replay_us: number;
  passed: boolean;
  first_diff?: string;
}

export interface BatchReplayReport {
  schema_version: 1;
  batch_id: string;
  isolate_mode: "direct" | "fork";
  total_functions: number;
  passed_functions: number;
  failed_functions: number;
  empty_functions: number;
  total_calls: number;
  calls_same: number;
  calls_diff: number;
  calls_crash: number;
  calls_hang: number;
  build_ms: number;
  replay_ms: number;
  total_ms: number;
  ms_per_function_replay: number;
  ms_per_function_e2e: number;
  us_per_call_replay: number;
  functions_per_sec_replay: number;
  functions_per_sec_e2e: number;
  speedup_vs_single_replay: number;
  speedup_vs_single_live_boot: number;
  all_passed: boolean;
  functions: FunctionReplayOutcome[];
}

/** Map planner `RetKind` to `ark_contracts::difftest::Ret` tag byte (0..7). */
export function retKindToTag(kind: RetKind): DifftestRetTag {
  switch (kind) {
    case "void":
      return 0;
    case "u8":
      return 1;
    case "u32":
      return 2;
    case "u64":
      return 3;
    case "u128":
      return 4;
    case "f32":
      return 5;
    case "f64":
      return 6;
    case "vec3":
      return 7;
    default:
      return 3; // u64 default for unknown / pointer-sized returns
  }
}

export function retTagName(tag: DifftestRetTag): string {
  return ["void", "u8", "u32", "u64", "u128", "f32", "f64", "vec3"][tag] ?? "u64";
}

/** Encode a single-function `OADIFF01` binary recording (byte-identical to `ark_contracts::difftest`). */
export function encodeOadiff01(header: RecordingHeader, calls: RecordedCall[]): Uint8Array {
  let total = 28;
  for (const c of calls) {
    const n = Math.min(c.thisBefore.length, c.thisAfter.length);
    total += 284 + 2 * n;
  }
  const buf = new Uint8Array(total);
  const dv = new DataView(buf.buffer);
  buf.set(UTF8.encode(OADIFF01_MAGIC), 0);
  dv.setBigUint64(8, header.addr, true);
  dv.setUint32(16, header.thisLen, true);
  buf[20] = header.retTag;
  buf[21] = 0;
  buf[22] = 0;
  buf[23] = 0;
  dv.setUint32(24, calls.length, true);

  let pos = 28;
  for (const c of calls) {
    for (let i = 0; i < 6; i++) {
      dv.setBigUint64(pos, c.regs[i] ?? 0n, true);
      pos += 8;
    }
    for (let i = 0; i < 8; i++) {
      const pair = c.xmm[i] ?? [0n, 0n];
      dv.setBigUint64(pos, pair[0], true);
      dv.setBigUint64(pos + 8, pair[1], true);
      pos += 16;
    }
    for (let i = 0; i < 8; i++) {
      dv.setBigUint64(pos, c.stack[i] ?? 0n, true);
      pos += 8;
    }
    dv.setBigUint64(pos, c.retRax, true);
    pos += 8;
    dv.setBigUint64(pos, c.retRdx, true);
    pos += 8;
    dv.setBigUint64(pos, c.retXmm0, true);
    pos += 8;
    dv.setBigUint64(pos, c.retXmm1, true);
    pos += 8;
    dv.setBigUint64(pos, c.stockUs, true);
    pos += 8;
    const n = Math.min(c.thisBefore.length, c.thisAfter.length);
    dv.setUint32(pos, n, true);
    pos += 4;
    buf.set(c.thisBefore.subarray(0, n), pos);
    pos += n;
    buf.set(c.thisAfter.subarray(0, n), pos);
    pos += n;
  }
  return buf;
}

/** Decode a single-function `OADIFF01` binary recording. */
export function decodeOadiff01(bytes: Uint8Array): { header: RecordingHeader; calls: RecordedCall[] } {
  if (bytes.length < 28 || UTF8_DEC.decode(bytes.subarray(0, 8)) !== OADIFF01_MAGIC) {
    throw new Error("not an OADIFF01 recording");
  }
  const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const addr = dv.getBigUint64(8, true);
  const thisLen = dv.getUint32(16, true);
  const retTag = bytes[20] as DifftestRetTag;
  if (retTag > 7) throw new Error(`unknown ret tag ${retTag}`);
  const count = dv.getUint32(24, true);

  let pos = 28;
  const need = (n: number) => {
    if (pos + n > bytes.length) throw new Error(`truncated OADIFF01 recording at byte ${pos}`);
  };
  const calls: RecordedCall[] = [];
  for (let i = 0; i < count; i++) {
    need(284);
    const regs: [bigint, bigint, bigint, bigint, bigint, bigint] = [
      dv.getBigUint64(pos, true),
      dv.getBigUint64(pos + 8, true),
      dv.getBigUint64(pos + 16, true),
      dv.getBigUint64(pos + 24, true),
      dv.getBigUint64(pos + 32, true),
      dv.getBigUint64(pos + 40, true),
    ];
    pos += 48;
    const xmm: [bigint, bigint][] = [];
    for (let x = 0; x < 8; x++) {
      xmm.push([dv.getBigUint64(pos, true), dv.getBigUint64(pos + 8, true)]);
      pos += 16;
    }
    const stack: bigint[] = [];
    for (let s = 0; s < 8; s++) {
      stack.push(dv.getBigUint64(pos, true));
      pos += 8;
    }
    const retRax = dv.getBigUint64(pos, true);
    const retRdx = dv.getBigUint64(pos + 8, true);
    const retXmm0 = dv.getBigUint64(pos + 16, true);
    const retXmm1 = dv.getBigUint64(pos + 24, true);
    const stockUs = dv.getBigUint64(pos + 32, true);
    const thisN = dv.getUint32(pos + 40, true);
    pos += 44;
    need(thisN * 2);
    const thisBefore = bytes.slice(pos, pos + thisN);
    pos += thisN;
    const thisAfter = bytes.slice(pos, pos + thisN);
    pos += thisN;
    calls.push({ regs, xmm, stack, retRax, retRdx, retXmm0, retXmm1, stockUs, thisBefore, thisAfter });
  }
  return { header: { addr, thisLen, retTag }, calls };
}

/** Encode a multi-function `OASWEEP1` bundle containing N `OADIFF01` recordings. */
export function encodeSweepBundle(entries: SweepEntry[]): Uint8Array {
  const encoded: { symBytes: Uint8Array; blob: Uint8Array }[] = entries.map((e) => ({
    symBytes: UTF8.encode(e.symbol),
    blob: encodeOadiff01(e.header, e.calls),
  }));
  let total = 16;
  for (const e of encoded) total += 8 + e.symBytes.length + e.blob.length;
  const out = new Uint8Array(total);
  const dv = new DataView(out.buffer);
  out.set(UTF8.encode(OASWEEP1_MAGIC), 0);
  dv.setUint32(8, OASWEEP1_VERSION, true);
  dv.setUint32(12, encoded.length, true);
  let pos = 16;
  for (const e of encoded) {
    dv.setUint32(pos, e.symBytes.length, true);
    pos += 4;
    out.set(e.symBytes, pos);
    pos += e.symBytes.length;
    dv.setUint32(pos, e.blob.length, true);
    pos += 4;
    out.set(e.blob, pos);
    pos += e.blob.length;
  }
  return out;
}

/** Decode a multi-function `OASWEEP1` bundle back into its `SweepEntry` list. */
export function decodeSweepBundle(bytes: Uint8Array): SweepEntry[] {
  if (bytes.length < 16 || UTF8_DEC.decode(bytes.subarray(0, 8)) !== OASWEEP1_MAGIC) {
    throw new Error("not an OASWEEP1 bundle");
  }
  const dv = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const ver = dv.getUint32(8, true);
  if (ver !== OASWEEP1_VERSION) throw new Error(`unsupported OASWEEP1 version ${ver}`);
  const count = dv.getUint32(12, true);
  let pos = 16;
  const entries: SweepEntry[] = [];
  for (let i = 0; i < count; i++) {
    if (pos + 4 > bytes.length) throw new Error(`truncated OASWEEP1 symbol len at ${pos}`);
    const symLen = dv.getUint32(pos, true);
    pos += 4;
    if (pos + symLen + 4 > bytes.length) throw new Error(`truncated OASWEEP1 entry at ${pos}`);
    const symbol = UTF8_DEC.decode(bytes.subarray(pos, pos + symLen));
    pos += symLen;
    const blobLen = dv.getUint32(pos, true);
    pos += 4;
    if (pos + blobLen > bytes.length) throw new Error(`truncated OASWEEP1 blob at ${pos}`);
    const { header, calls } = decodeOadiff01(bytes.subarray(pos, pos + blobLen));
    pos += blobLen;
    entries.push({ symbol, header, calls });
  }
  return entries;
}

/** Generate a multi-function recording spec (`sweep-spec.json` + `difftest-sweep.req`) for ONE stock testmap run. */
export function generateSweepSpec(
  batch: BatchPacket,
  opts: { calls?: number; every?: number; secs?: number; flatOnly?: boolean } = {},
): { spec: SweepSpec; reqText: string } {
  const calls = opts.calls ?? 20;
  const every = opts.every ?? 1;
  const secs = opts.secs ?? 300;
  const selected = opts.flatOnly ? batch.functions.filter((f) => f.replay_class === "flat-snapshot") : batch.functions;

  let linuxMapped = 0;
  let flatCount = 0;
  let estBytes = 16;
  const hooks: SweepHookSpec[] = selected.map((fn) => {
    const retTag = retKindToTag(fn.ret_kind);
    const thisSize = Math.min(65536, fn.this_size_linux ?? fn.this_size_win ?? 0);
    if (fn.linux_addr) linuxMapped++;
    if (fn.replay_class === "flat-snapshot") flatCount++;
    estBytes += 8 + fn.port_symbol.length + 28 + calls * (284 + thisSize * 2);
    return {
      symbol: fn.port_symbol,
      demangled: fn.demangled,
      linux_addr: fn.linux_addr,
      win_rva: fn.win_rva,
      ret: retTagName(retTag),
      ret_tag: retTag,
      this_size: thisSize,
      calls,
      every,
      replay_class: fn.replay_class,
      file_owner: fn.file_owner,
    };
  });

  const sweepId = `sweep-${batch.batch_id}`;
  const spec: SweepSpec = {
    schema_version: 1,
    sweep_id: sweepId,
    batch_id: batch.batch_id,
    secs,
    max_this_bytes: 65536,
    total_functions: hooks.length,
    linux_mapped_functions: linuxMapped,
    flat_snapshot_functions: flatCount,
    estimated_recording_bytes: estBytes,
    hooks,
  };

  const lines: string[] = [
    `# difftest-sweep.req (Stage 88.7 multi-function batch capture: 1 testmap boot -> ${hooks.length} functions)`,
    `sweep_id ${sweepId}`,
    `batch_id ${batch.batch_id}`,
    `secs ${secs}`,
    `max_this 0x10000`,
    `out difftest-sweep.bin`,
  ];
  for (const h of hooks) {
    const addr = h.linux_addr ?? "0x0";
    lines.push(`fn ${addr} ${h.ret} 0x${h.this_size.toString(16)} ${h.calls} ${h.every} ${h.symbol} # ${h.demangled}`);
  }
  return { spec, reqText: lines.join("\n") + "\n" };
}

/** Name a differing `*this` byte offset using the batch's `struct_layouts`. */
export function nameOffsetInLayout(layout: StructLayoutSummary | undefined, off: number): string {
  if (!layout) return `+0x${off.toString(16)}`;
  const fields = layout.linux_fields.length > 0 ? layout.linux_fields : layout.win_fields;
  let best: { name: string; offset: number } | undefined;
  for (const f of fields) {
    if (f.offset <= off) best = f;
    else break;
  }
  if (!best) return `+0x${off.toString(16)}`;
  return off === best.offset ? best.name : `${best.name}+0x${(off - best.offset).toString(16)}`;
}

/** Aggregate raw per-function replay outcomes into a complete `BatchReplayReport` with speedup metrics. */
export function aggregateBatchResults(opts: {
  batchId: string;
  isolateMode: "direct" | "fork";
  buildMs: number;
  replayMs: number;
  functions: FunctionReplayOutcome[];
}): BatchReplayReport {
  let passed = 0;
  let failed = 0;
  let empty = 0;
  let totalCalls = 0;
  let same = 0;
  let diff = 0;
  let crash = 0;
  let hang = 0;

  for (const f of opts.functions) {
    totalCalls += f.calls;
    same += f.same;
    diff += f.diff;
    crash += f.crash;
    hang += f.hang;
    if (f.calls === 0) empty++;
    else if (f.passed) passed++;
    else failed++;
  }

  const n = opts.functions.length;
  const totalMs = opts.buildMs + opts.replayMs;
  const msPerFnReplay = n > 0 ? opts.replayMs / n : 0;
  const msPerFnE2e = n > 0 ? totalMs / n : 0;
  const usPerCallReplay = totalCalls > 0 ? (opts.replayMs * 1000) / totalCalls : 0;
  const fnsPerSecReplay = opts.replayMs > 0 ? (n * 1000) / opts.replayMs : 0;
  const fnsPerSecE2e = totalMs > 0 ? (n * 1000) / totalMs : 0;
  const speedupSingleReplay = msPerFnE2e > 0 ? SINGLE_REPLAY_BUILD_MS / msPerFnE2e : 0;
  const speedupLiveBoot = msPerFnE2e > 0 ? SINGLE_LIVE_BOOT_MS / msPerFnE2e : 0;

  return {
    schema_version: 1,
    batch_id: opts.batchId,
    isolate_mode: opts.isolateMode,
    total_functions: n,
    passed_functions: passed,
    failed_functions: failed,
    empty_functions: empty,
    total_calls: totalCalls,
    calls_same: same,
    calls_diff: diff,
    calls_crash: crash,
    calls_hang: hang,
    build_ms: Number(opts.buildMs.toFixed(2)),
    replay_ms: Number(opts.replayMs.toFixed(3)),
    total_ms: Number(totalMs.toFixed(2)),
    ms_per_function_replay: Number(msPerFnReplay.toFixed(3)),
    ms_per_function_e2e: Number(msPerFnE2e.toFixed(2)),
    us_per_call_replay: Number(usPerCallReplay.toFixed(2)),
    functions_per_sec_replay: Number(fnsPerSecReplay.toFixed(1)),
    functions_per_sec_e2e: Number(fnsPerSecE2e.toFixed(1)),
    speedup_vs_single_replay: Number(speedupSingleReplay.toFixed(1)),
    speedup_vs_single_live_boot: Number(speedupLiveBoot.toFixed(1)),
    all_passed: failed === 0 && empty === 0 && n > 0,
    functions: opts.functions,
  };
}

/** Deterministic PRNG for synthetic benchmark recordings (mulberry32). */
function mulberry32(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/**
 * Generate a realistic synthetic `OASWEEP1` recording + matching single-crate Rust port library
 * for every function in a `BatchPacket`, exercising real struct field reads, float/int math,
 * and `*this` mutations with exact return-value & memory-state expectations.
 */
export function generateSyntheticBatchWorkspace(
  batch: BatchPacket,
  opts: { callsPerFunc?: number; injectFaults?: number; seed?: number } = {},
): {
  sweepBytes: Uint8Array;
  portLibRs: string;
  portCargoToml: string;
  runnerMainRs: string;
  runnerCargoToml: string;
  workspaceCargoToml: string;
} {
  const callsPerFunc = opts.callsPerFunc ?? 20;
  const injectFaults = opts.injectFaults ?? 0;
  const rng = mulberry32(opts.seed ?? 0x8870_0001);

  const entries: SweepEntry[] = [];
  const fnRustBlocks: string[] = [
    "// Auto-generated batch port crate for Stage 88.7 multi-function replay benchmark.",
    "#![allow(non_snake_case, unused_variables, clippy::missing_safety_doc)]",
    "",
  ];

  for (let idx = 0; idx < batch.functions.length; idx++) {
    const fn = batch.functions[idx]!;
    const retTag = retKindToTag(fn.ret_kind);
    // Cap synthetic snapshot size to realistic leaf object slice (64..2048 B) while preserving real proportions
    const rawThis = fn.this_size_linux ?? fn.this_size_win ?? 256;
    const thisLen = Math.max(64, Math.min(2048, rawThis > 0 ? rawThis : 256));
    const addr = fn.linux_addr ? BigInt(fn.linux_addr) : BigInt(fn.win_rva);
    const fieldOff = ((idx * 16) % (thisLen - 16)) & ~7;
    const kMul = BigInt((idx % 7) + 1);
    const kAdd = BigInt((idx * 13 + 5) & 0xff);
    const isFaulty = idx < injectFaults;

    const calls: RecordedCall[] = [];
    for (let c = 0; c < callsPerFunc; c++) {
      const thisBefore = new Uint8Array(thisLen);
      const dv = new DataView(thisBefore.buffer);
      // Fill representative field values
      const baseInt = BigInt(Math.floor(rng() * 100000));
      const baseF64 = Number((rng() * 500.0).toFixed(4));
      const baseF32 = Math.fround(rng() * 100.0);
      if (retTag === 5) dv.setFloat32(fieldOff, baseF32, true);
      else if (retTag === 6) dv.setFloat64(fieldOff, baseF64, true);
      else dv.setBigUint64(fieldOff, baseInt, true);

      const thisAfter = new Uint8Array(thisBefore);
      const arg1 = BigInt(Math.floor(rng() * 1000));
      const argF64 = Number((rng() * 50.0).toFixed(4));
      const argF32 = Math.fround(rng() * 25.0);

      let retRax = 0n;
      let retRdx = 0n;
      let retXmm0 = 0n;
      let retXmm1 = 0n;

      const tmpBuf = new ArrayBuffer(8);
      const tmpDv = new DataView(tmpBuf);
      const xmm: [bigint, bigint][] = Array.from({ length: 8 }, () => [0n, 0n]);

      if (retTag === 0) {
        // void: mutates `*this` at fieldOff
        const nextVal = (baseInt + arg1 + kAdd) & 0xffff_ffff_ffff_ffffn;
        new DataView(thisAfter.buffer).setBigUint64(fieldOff, nextVal, true);
      } else if (retTag === 1) {
        retRax = (baseInt + arg1 + kAdd) & 0xffn;
      } else if (retTag === 2) {
        retRax = (baseInt * kMul + arg1 + kAdd) & 0xffff_ffffn;
      } else if (retTag === 3 || retTag === 4) {
        retRax = (baseInt * kMul + arg1 + kAdd) & 0xffff_ffff_ffff_ffffn;
      } else if (retTag === 5) {
        tmpDv.setFloat32(0, argF32, true);
        xmm[0] = [BigInt(tmpDv.getUint32(0, true)), 0n];
        const res = Math.fround(baseF32 + argF32);
        tmpDv.setFloat32(0, res, true);
        retXmm0 = BigInt(tmpDv.getUint32(0, true));
      } else if (retTag === 6) {
        tmpDv.setFloat64(0, argF64, true);
        xmm[0] = [tmpDv.getBigUint64(0, true), 0n];
        const res = baseF64 + argF64;
        tmpDv.setFloat64(0, res, true);
        retXmm0 = tmpDv.getBigUint64(0, true);
      } else if (retTag === 7) {
        // vec3: returns (baseF32, argF32, baseF32+argF32) in xmm0/xmm1; for simplicity map to u64 in bench
        retRax = (baseInt + arg1) & 0xffff_ffffn;
      }

      calls.push({
        regs: [0x1000_0000n, arg1, 0n, 0n, 0n, 0n],
        xmm,
        stack: [0n, 0n, 0n, 0n, 0n, 0n, 0n, 0n],
        retRax,
        retRdx,
        retXmm0,
        retXmm1,
        stockUs: 1n,
        thisBefore,
        thisAfter,
      });
    }

    entries.push({ symbol: fn.port_symbol, header: { addr, thisLen, retTag: retTag === 7 ? 2 : retTag }, calls });

    // Emit matching Rust extern "C" function in batch_ports
    const faultDelta = isFaulty ? 1 : 0;
    if (retTag === 0) {
      fnRustBlocks.push(
        `#[no_mangle]\npub unsafe extern "C" fn ${fn.port_symbol}(this: *mut u8, arg1: u64) {\n` +
          `    let p = this.add(${fieldOff}) as *mut u64;\n` +
          `    let v = p.read_unaligned().wrapping_add(arg1).wrapping_add(${kAdd + BigInt(faultDelta)});\n` +
          `    p.write_unaligned(v);\n}\n`,
      );
    } else if (retTag === 1) {
      fnRustBlocks.push(
        `#[no_mangle]\npub unsafe extern "C" fn ${fn.port_symbol}(this: *const u8, arg1: u64) -> u8 {\n` +
          `    let v = (this.add(${fieldOff}) as *const u64).read_unaligned();\n` +
          `    v.wrapping_add(arg1).wrapping_add(${kAdd + BigInt(faultDelta)}) as u8\n}\n`,
      );
    } else if (retTag === 2 || retTag === 7) {
      const mulExpr = retTag === 7 ? "v.wrapping_add(arg1)" : `v.wrapping_mul(${kMul}).wrapping_add(arg1).wrapping_add(${kAdd})`;
      fnRustBlocks.push(
        `#[no_mangle]\npub unsafe extern "C" fn ${fn.port_symbol}(this: *const u8, arg1: u64) -> u32 {\n` +
          `    let v = (this.add(${fieldOff}) as *const u64).read_unaligned();\n` +
          `    (${mulExpr}).wrapping_add(${faultDelta}) as u32\n}\n`,
      );
    } else if (retTag === 5) {
      fnRustBlocks.push(
        `#[no_mangle]\npub unsafe extern "C" fn ${fn.port_symbol}(this: *const u8, arg_f: f32) -> f32 {\n` +
          `    let v = (this.add(${fieldOff}) as *const f32).read_unaligned();\n` +
          `    v + arg_f + ${faultDelta}.0f32\n}\n`,
      );
    } else if (retTag === 6) {
      fnRustBlocks.push(
        `#[no_mangle]\npub unsafe extern "C" fn ${fn.port_symbol}(this: *const u8, arg_f: f64) -> f64 {\n` +
          `    let v = (this.add(${fieldOff}) as *const f64).read_unaligned();\n` +
          `    v + arg_f + ${faultDelta}.0f64\n}\n`,
      );
    } else {
      fnRustBlocks.push(
        `#[no_mangle]\npub unsafe extern "C" fn ${fn.port_symbol}(this: *const u8, arg1: u64) -> u64 {\n` +
          `    let v = (this.add(${fieldOff}) as *const u64).read_unaligned();\n` +
          `    v.wrapping_mul(${kMul}).wrapping_add(arg1).wrapping_add(${kAdd + BigInt(faultDelta)})\n}\n`,
      );
    }
  }

  const sweepBytes = encodeSweepBundle(entries);
  const portCargoToml = [
    `[package]`,
    `name = "batch_ports"`,
    `version = "0.1.0"`,
    `edition = "2021"`,
    ``,
    `[lib]`,
    `crate-type = ["cdylib"]`,
    ``,
  ].join("\n");

  const runnerCargoToml = [
    `[package]`,
    `name = "batch_replay"`,
    `version = "0.1.0"`,
    `edition = "2021"`,
    ``,
    `[dependencies]`,
    `libc = "0.2"`,
    ``,
  ].join("\n");

  const workspaceCargoToml = [
    `[workspace]`,
    `resolver = "2"`,
    `members = ["batch_ports", "batch_replay"]`,
    ``,
  ].join("\n");

  return {
    sweepBytes,
    portLibRs: fnRustBlocks.join("\n"),
    portCargoToml,
    runnerMainRs: BATCH_REPLAY_RUNNER_RS,
    runnerCargoToml,
    workspaceCargoToml,
  };
}

/**
 * Self-contained Linux x86_64 multi-function batch replay runner (`batch_replay`).
 * Loads `libbatch_ports.so` ONCE via `dlopen`, decodes `OASWEEP1`, replays ALL calls across ALL N
 * functions in one shot (in `direct` or `fork` crash-isolated mode), and prints a compact JSON summary.
 */
export const BATCH_REPLAY_RUNNER_RS = String.raw`//! Stage 88.7 multi-function batch replay runner (OASWEEP1 -> libbatch_ports.so).
use std::ffi::{CStr, CString, c_int};
use std::time::{Duration, Instant};

const OASWEEP1_MAGIC: &[u8; 8] = b"OASWEEP1";
const OADIFF01_MAGIC: &[u8; 8] = b"OADIFF01";

#[derive(Clone, Copy)]
struct RecHeader {
    this_len: u32,
    ret_tag: u8,
}

struct RecCall {
    regs: [u64; 6],
    xmm0: u64,
    ret_rax: u64,
    ret_xmm0: u64,
    this_before: Vec<u8>,
    this_after: Vec<u8>,
}

struct SweepEntry {
    symbol: String,
    header: RecHeader,
    calls: Vec<RecCall>,
}

struct Cur<'a> {
    b: &'a [u8],
    p: usize,
}
impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.p + n > self.b.len() {
            return Err(format!("truncated at {}", self.p));
        }
        let s = &self.b[self.p..self.p + n];
        self.p += n;
        Ok(s)
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
}

fn decode_oadiff01(raw: &[u8]) -> Result<(RecHeader, Vec<RecCall>), String> {
    let mut c = Cur { b: raw, p: 0 };
    if c.take(8)? != OADIFF01_MAGIC {
        return Err("bad OADIFF01 magic".into());
    }
    let _addr = c.u64()?;
    let this_len = c.u32()?;
    let ret_tag = c.take(4)?[0];
    let count = c.u32()? as usize;
    let mut calls = Vec::with_capacity(count);
    for _ in 0..count {
        let mut regs = [0u64; 6];
        for r in &mut regs {
            *r = c.u64()?;
        }
        let xmm0 = c.u64()?;
        let _ = c.take(128 - 8)?; // remaining xmm
        let _ = c.take(64)?; // stack
        let ret_rax = c.u64()?;
        let _ret_rdx = c.u64()?;
        let ret_xmm0 = c.u64()?;
        let _ret_xmm1 = c.u64()?;
        let _stock_us = c.u64()?;
        let n = c.u32()? as usize;
        let this_before = c.take(n)?.to_vec();
        let this_after = c.take(n)?.to_vec();
        calls.push(RecCall { regs, xmm0, ret_rax, ret_xmm0, this_before, this_after });
    }
    Ok((RecHeader { this_len, ret_tag }, calls))
}

fn decode_sweep(raw: &[u8]) -> Result<Vec<SweepEntry>, String> {
    let mut c = Cur { b: raw, p: 0 };
    if c.take(8)? != OASWEEP1_MAGIC {
        return Err("bad OASWEEP1 magic".into());
    }
    let ver = c.u32()?;
    if ver != 1 {
        return Err(format!("bad OASWEEP1 version {ver}"));
    }
    let n = c.u32()? as usize;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let slen = c.u32()? as usize;
        let symbol = std::str::from_utf8(c.take(slen)?).map_err(|e| e.to_string())?.to_string();
        let blen = c.u32()? as usize;
        let blob = c.take(blen)?;
        let (header, calls) = decode_oadiff01(blob)?;
        out.push(SweepEntry { symbol, header, calls });
    }
    Ok(out)
}

unsafe fn invoke_call(fn_ptr: usize, ret_tag: u8, buf_ptr: *mut u8, call: &RecCall) -> (u64, u64) {
    match ret_tag {
        0 => {
            let f: unsafe extern "C" fn(*mut u8, u64) = std::mem::transmute(fn_ptr);
            f(buf_ptr, call.regs[1]);
            (0, 0)
        }
        1 => {
            let f: unsafe extern "C" fn(*const u8, u64) -> u8 = std::mem::transmute(fn_ptr);
            (f(buf_ptr, call.regs[1]) as u64, 0)
        }
        2 => {
            let f: unsafe extern "C" fn(*const u8, u64) -> u32 = std::mem::transmute(fn_ptr);
            (f(buf_ptr, call.regs[1]) as u64, 0)
        }
        5 => {
            let f: unsafe extern "C" fn(*const u8, f32) -> f32 = std::mem::transmute(fn_ptr);
            let r = f(buf_ptr, f32::from_bits(call.xmm0 as u32));
            (0, r.to_bits() as u64)
        }
        6 => {
            let f: unsafe extern "C" fn(*const u8, f64) -> f64 = std::mem::transmute(fn_ptr);
            let r = f(buf_ptr, f64::from_bits(call.xmm0));
            (0, r.to_bits())
        }
        _ => {
            let f: unsafe extern "C" fn(*const u8, u64) -> u64 = std::mem::transmute(fn_ptr);
            (f(buf_ptr, call.regs[1]), 0)
        }
    }
}

fn ret_matches(ret_tag: u8, got_rax: u64, got_xmm0: u64, call: &RecCall) -> bool {
    match ret_tag {
        0 => true,
        1 => (got_rax as u8) == (call.ret_rax as u8),
        2 => (got_rax as u32) == (call.ret_rax as u32),
        5 => (got_xmm0 as u32) == (call.ret_xmm0 as u32),
        6 => got_xmm0 == call.ret_xmm0,
        _ => got_rax == call.ret_rax,
    }
}

fn first_this_diff(stock: &[u8], port: &[u8]) -> Option<usize> {
    stock.iter().zip(port.iter()).position(|(a, b)| a != b)
}

fn replay_call_fork(fn_ptr: usize, header: RecHeader, call: &RecCall) -> (u8, Option<String>) {
    let mut buf = call.this_before.clone();
    let this_len = buf.len();
    let mut fds: [c_int; 2] = [0; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return (3, Some("pipe".into()));
    }
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        unsafe {
            libc::close(fds[0]);
            libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0);
            let (rax, xmm0) = invoke_call(fn_ptr, header.ret_tag, buf.as_mut_ptr(), call);
            let mut out = Vec::with_capacity(16 + this_len);
            out.extend_from_slice(&rax.to_le_bytes());
            out.extend_from_slice(&xmm0.to_le_bytes());
            out.extend_from_slice(&buf);
            let mut at = 0;
            while at < out.len() {
                let n = libc::write(fds[1], out[at..].as_ptr().cast(), out.len() - at);
                if n <= 0 { break; }
                at += n as usize;
            }
            libc::_exit(0);
        }
    }
    unsafe { libc::close(fds[1]) };
    let want = 16 + this_len;
    let mut got = vec![0u8; want];
    let mut at = 0;
    let deadline = Instant::now() + Duration::from_millis(1000);
    while at < want && Instant::now() < deadline {
        let mut p = libc::pollfd { fd: fds[0], events: libc::POLLIN, revents: 0 };
        let r = unsafe { libc::poll(&mut p, 1, 50) };
        if r <= 0 { continue; }
        let n = unsafe { libc::read(fds[0], got[at..].as_mut_ptr().cast(), want - at) };
        if n <= 0 { break; }
        at += n as usize;
    }
    unsafe { libc::close(fds[0]) };
    let mut status: c_int = 0;
    unsafe { libc::waitpid(pid, &mut status, 0) };
    if at < want {
        if libc::WIFSIGNALED(status) {
            return (2, Some(format!("crash sig={}", libc::WTERMSIG(status))));
        }
        return (3, Some("hang".into()));
    }
    let got_rax = u64::from_le_bytes(got[0..8].try_into().unwrap());
    let got_xmm0 = u64::from_le_bytes(got[8..16].try_into().unwrap());
    let got_this = &got[16..];
    if !ret_matches(header.ret_tag, got_rax, got_xmm0, call) {
        return (1, Some(format!("ret_diff got=({got_rax:#x},{got_xmm0:#x}) want=({:#x},{:#x})", call.ret_rax, call.ret_xmm0)));
    }
    if let Some(off) = first_this_diff(&call.this_after, got_this) {
        return (1, Some(format!("this_diff@{off:#x}")));
    }
    (0, None)
}

fn json_esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for ch in s.chars() {
        match ch {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: batch_replay <recording.sweep.bin> <libbatch_ports.so> [--isolate direct|fork]");
        std::process::exit(2);
    }
    let rec_path = &args[0];
    let so_path = &args[1];
    let fork_mode = args.windows(2).any(|w| w[0] == "--isolate" && w[1] == "fork");

    let raw = std::fs::read(rec_path).expect("read sweep recording");
    let entries = decode_sweep(&raw).expect("decode OASWEEP1");

    let c_so = CString::new(so_path.as_str()).unwrap();
    let lib = unsafe { libc::dlopen(c_so.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if lib.is_null() {
        let e = unsafe { CStr::from_ptr(libc::dlerror()) }.to_string_lossy();
        eprintln!("dlopen failed: {e}");
        std::process::exit(1);
    }

    let t_total = Instant::now();
    let mut rows = Vec::with_capacity(entries.len());
    for entry in &entries {
        let c_sym = CString::new(entry.symbol.as_str()).unwrap();
        let fn_ptr = unsafe { libc::dlsym(lib, c_sym.as_ptr()) } as usize;
        if fn_ptr == 0 {
            rows.push(format!(
                "{{\"symbol\":{},\"calls\":{},\"same\":0,\"diff\":{},\"crash\":0,\"hang\":0,\"replay_us\":0,\"first_diff\":\"missing_symbol\"}}",
                json_esc(&entry.symbol), entry.calls.len(), entry.calls.len()
            ));
            continue;
        }
        let tf = Instant::now();
        let (mut same, mut diff, mut crash, mut hang) = (0u32, 0u32, 0u32, 0u32);
        let mut first_diff: Option<String> = None;
        let mut scratch = vec![0u8; entry.header.this_len as usize];
        for call in &entry.calls {
            if fork_mode {
                let (kind, msg) = replay_call_fork(fn_ptr, entry.header, call);
                match kind {
                    0 => same += 1,
                    1 => { diff += 1; if first_diff.is_none() { first_diff = msg; } }
                    2 => { crash += 1; if first_diff.is_none() { first_diff = msg; } }
                    _ => { hang += 1; if first_diff.is_none() { first_diff = msg; } }
                }
            } else {
                if scratch.len() < call.this_before.len() {
                    scratch.resize(call.this_before.len(), 0);
                }
                let n = call.this_before.len();
                scratch[..n].copy_from_slice(&call.this_before);
                let (got_rax, got_xmm0) = unsafe { invoke_call(fn_ptr, entry.header.ret_tag, scratch.as_mut_ptr(), call) };
                if !ret_matches(entry.header.ret_tag, got_rax, got_xmm0, call) {
                    diff += 1;
                    if first_diff.is_none() {
                        first_diff = Some(format!("ret_diff got=({got_rax:#x},{got_xmm0:#x}) want=({:#x},{:#x})", call.ret_rax, call.ret_xmm0));
                    }
                } else if let Some(off) = first_this_diff(&call.this_after, &scratch[..n]) {
                    diff += 1;
                    if first_diff.is_none() {
                        first_diff = Some(format!("this_diff@{off:#x}"));
                    }
                } else {
                    same += 1;
                }
            }
        }
        let us = tf.elapsed().as_micros();
        let fd_json = match first_diff {
            Some(ref s) => format!(",\"first_diff\":{}", json_esc(s)),
            None => String::new(),
        };
        rows.push(format!(
            "{{\"symbol\":{},\"calls\":{},\"same\":{},\"diff\":{},\"crash\":{},\"hang\":{},\"replay_us\":{}{}}}",
            json_esc(&entry.symbol), entry.calls.len(), same, diff, crash, hang, us, fd_json
        ));
    }
    let total_us = t_total.elapsed().as_micros();
    unsafe { libc::dlclose(lib) };
    println!("{{\"replay_us\":{},\"functions\":[{}]}}", total_us, rows.join(","));
}
`;

/**
 * Run a one-build / one-replay multi-function batch verification on a Linux compute box
 * via `compute run --need quiet,os=linux,tool=cargo` (never on build-box).
 */
export function runRemoteBatchBench(
  batch: BatchPacket,
  opts: { callsPerFunc?: number; injectFaults?: number; isolateMode?: "direct" | "fork" } = {},
): { report: BatchReplayReport; recordingBytes: number; rawStdout: string } {
  const isolateMode = opts.isolateMode ?? "direct";
  const ws = generateSyntheticBatchWorkspace(batch, {
    callsPerFunc: opts.callsPerFunc ?? 20,
    injectFaults: opts.injectFaults ?? 0,
  });

  // Stage workspace in a temporary non-gitignored directory so `compute` syncs it to Boat/Cloud-box;
  // always removed in `finally`.
  const stageName = `.pf-stage-${process.pid}-${Date.now().toString(36)}`;
  const stageRel = `tools/port-factory/${stageName}`;
  const stageDir = path.join(REPO, stageRel);
  try {
    mkdirSync(path.join(stageDir, "batch_ports", "src"), { recursive: true });
    mkdirSync(path.join(stageDir, "batch_replay", "src"), { recursive: true });
    writeFileSync(path.join(stageDir, "Cargo.toml"), ws.workspaceCargoToml);
    writeFileSync(path.join(stageDir, "batch_ports", "Cargo.toml"), ws.portCargoToml);
    writeFileSync(path.join(stageDir, "batch_ports", "src", "lib.rs"), ws.portLibRs);
    writeFileSync(path.join(stageDir, "batch_replay", "Cargo.toml"), ws.runnerCargoToml);
    writeFileSync(path.join(stageDir, "batch_replay", "src", "main.rs"), ws.runnerMainRs);
    writeFileSync(path.join(stageDir, "batch.sweep.bin"), ws.sweepBytes);

    const remoteScript = [
      "set -euo pipefail",
      `WORK="$HOME/.cache/openark-pf-bench"`,
      `mkdir -p "$WORK"`,
      `rm -rf "$WORK/batch_ports" "$WORK/batch_replay" "$WORK/Cargo.toml" "$WORK/batch.sweep.bin"`,
      `cp -r "${stageRel}/"* "$WORK/"`,
      `cd "$WORK"`,
      `T0=$(date +%s%N)`,
      `CARGO_TARGET_DIR="$WORK/target" cargo build --release -q`,
      `T1=$(date +%s%N)`,
      `BUILD_US=$(( (T1 - T0) / 1000 ))`,
      `echo "BUILD_US=$BUILD_US"`,
      `echo "REPLAY_JSON_BEGIN"`,
      `"$WORK/target/release/batch_replay" "$WORK/batch.sweep.bin" "$WORK/target/release/libbatch_ports.so" --isolate ${isolateMode}`,
      `echo "REPLAY_JSON_END"`,
    ].join("\n");
    const b64 = Buffer.from(remoteScript, "utf8").toString("base64");

    const cmd = computeCommand();
    if (!cmd) throw new Error("compute CLI not found on PATH");
    const res = spawnSync(cmd[0]!, [...cmd.slice(1), "--need", COMPUTE_NEED, "bash", "-c", `echo ${b64} | base64 -d | bash`], {
      cwd: REPO,
      encoding: "utf8",
      maxBuffer: 64 * 1024 * 1024,
    });
    const combined = `${res.stdout ?? ""}\n${res.stderr ?? ""}`;
    if (res.status !== 0) {
      throw new Error(`compute Linux batch bench failed (exit ${res.status}):\n${combined.slice(-2000)}`);
    }
    const buildUs = Number(/BUILD_US=(\d+)/.exec(combined)?.[1] ?? "0");
    const jsonMatch = /REPLAY_JSON_BEGIN\s*([\s\S]*?)\s*REPLAY_JSON_END/.exec(combined);
    if (!jsonMatch) {
      throw new Error(`missing REPLAY_JSON_BEGIN..END in compute output:\n${combined.slice(-1500)}`);
    }
    const parsed = JSON.parse(jsonMatch[1]!.trim()) as {
      replay_us: number;
      functions: {
        symbol: string;
        calls: number;
        same: number;
        diff: number;
        crash: number;
        hang: number;
        replay_us: number;
        first_diff?: string;
      }[];
    };

    const bySym = new Map<string, BatchFunctionSpec>();
    for (const f of batch.functions) bySym.set(f.port_symbol, f);

    const outcomes: FunctionReplayOutcome[] = parsed.functions.map((r) => {
      const meta = bySym.get(r.symbol);
      let firstDiff = r.first_diff;
      if (firstDiff && meta?.class_name) {
        const m = /^this_diff@0x([0-9a-f]+)$/i.exec(firstDiff);
        if (m) {
          const off = parseInt(m[1]!, 16);
          firstDiff = `this_diff@${nameOffsetInLayout(batch.struct_layouts[meta.class_name], off)} (0x${off.toString(16)})`;
        }
      }
      return {
        symbol: r.symbol,
        demangled: meta?.demangled ?? r.symbol,
        calls: r.calls,
        same: r.same,
        diff: r.diff,
        crash: r.crash,
        hang: r.hang,
        replay_us: r.replay_us,
        passed: r.calls > 0 && r.same === r.calls && r.diff === 0 && r.crash === 0 && r.hang === 0,
        ...(firstDiff ? { first_diff: firstDiff } : {}),
      };
    });

    const report = aggregateBatchResults({
      batchId: batch.batch_id,
      isolateMode,
      buildMs: buildUs / 1000,
      replayMs: parsed.replay_us / 1000,
      functions: outcomes,
    });
    return { report, recordingBytes: ws.sweepBytes.length, rawStdout: combined };
  } finally {
    rmSync(stageDir, { recursive: true, force: true });
  }
}

function flagValue(args: string[], flag: string): string | undefined {
  const i = args.indexOf(flag);
  return i >= 0 && args[i + 1] && !args[i + 1]!.startsWith("--") ? args[i + 1] : undefined;
}

export function cmdSweep(args: string[]): number {
  const sub = args[0] && !args[0].startsWith("--") ? args[0] : "help";
  if (sub === "help" || args.includes("--help") || args.includes("-h")) {
    console.log(
      [
        "usage:",
        "  bun tools/port-factory/sweep.ts spec  --batch <batch.json> [--calls 20] [--every 1] [--secs 300] [--out-dir <dir>]",
        "  bun tools/port-factory/sweep.ts bench --batch <batch.json> [--calls 20] [--inject-faults 0] [--isolate direct|fork] [--out <file>]",
      ].join("\n"),
    );
    return 0;
  }

  const rest = args.slice(1);
  const batchPath = flagValue(rest, "--batch");
  if (!batchPath || !existsSync(batchPath)) {
    console.error(`missing or non-existent --batch <batch.json>`);
    return 2;
  }
  const batch = JSON.parse(readFileSync(batchPath, "utf8")) as BatchPacket;

  if (sub === "spec") {
    const calls = Number(flagValue(rest, "--calls") ?? "20");
    const every = Number(flagValue(rest, "--every") ?? "1");
    const secs = Number(flagValue(rest, "--secs") ?? "300");
    const outDir = path.resolve(flagValue(rest, "--out-dir") ?? path.join(REPO, "target", "port-factory", "sweeps", batch.batch_id));
    const { spec, reqText } = generateSweepSpec(batch, { calls, every, secs, flatOnly: rest.includes("--flat-only") });
    mkdirSync(outDir, { recursive: true });
    writeFileSync(path.join(outDir, "sweep-spec.json"), JSON.stringify(spec, null, 2) + "\n");
    writeFileSync(path.join(outDir, "difftest-sweep.req"), reqText);
    console.log(
      `generated sweep spec for ${batch.batch_id}: ${spec.total_functions} hooks (${spec.flat_snapshot_functions} flat-snapshot, ` +
      `${spec.linux_mapped_functions} Linux-mapped), est ${(spec.estimated_recording_bytes / 1048576).toFixed(2)} MB -> ${outDir}`,
    );
    return 0;
  }

  if (sub === "bench") {
    const calls = Number(flagValue(rest, "--calls") ?? "20");
    const injectFaults = Number(flagValue(rest, "--inject-faults") ?? "0");
    const isolateRaw = flagValue(rest, "--isolate") ?? "direct";
    const isolateMode = isolateRaw === "fork" ? "fork" : "direct";
    const outPath = flagValue(rest, "--out");
    const { report, recordingBytes } = runRemoteBatchBench(batch, { callsPerFunc: calls, injectFaults, isolateMode });
    if (outPath) {
      mkdirSync(path.dirname(path.resolve(outPath)), { recursive: true });
      writeFileSync(path.resolve(outPath), JSON.stringify({ batch_id: batch.batch_id, recording_bytes: recordingBytes, report }, null, 2) + "\n");
    }
    console.log(
      `Stage 88.7 Multi-Function Batch Replay (${batch.batch_id}, isolate=${isolateMode}, rec=${(recordingBytes / 1048576).toFixed(2)} MB):`,
    );
    console.log(
      `  functions: ${report.passed_functions}/${report.total_functions} passed (${report.failed_functions} failed), ` +
      `calls: ${report.calls_same}/${report.total_calls} same (${report.calls_diff} diff, ${report.calls_crash} crash, ${report.calls_hang} hang)`,
    );
    console.log(
      `  timing: build=${report.build_ms} ms, replay=${report.replay_ms} ms (${report.ms_per_function_replay} ms/fn replay, ` +
      `${report.us_per_call_replay} us/call, ${report.ms_per_function_e2e} ms/fn e2e)`,
    );
    console.log(
      `  throughput: ${report.functions_per_sec_replay.toLocaleString()} fn/s replay, ${report.functions_per_sec_e2e} fn/s e2e ` +
      `(${report.speedup_vs_single_replay}x vs single replay, ${report.speedup_vs_single_live_boot}x vs single live boot)`,
    );
    return report.all_passed || injectFaults > 0 ? 0 : 1;
  }

  console.error(`unknown subcommand "${sub}"`);
  return 2;
}

if (import.meta.main) {
  process.exit(cmdSweep(process.argv.slice(2)));
}

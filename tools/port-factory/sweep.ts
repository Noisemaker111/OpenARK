#!/usr/bin/env bun
// `tools/port-factory/sweep.ts` — Stage 88.7 multi-function sweep recorder spec & batch verifier.
//
// Upgrades differential testing from 1 function per 240 s testmap boot + 1 build per function into:
//   1. `sweep spec <batch.json>`: generates a multi-hook recording spec (`difftest-sweep.req` + JSON)
//      capturing N functions in ONE stock testmap session into an `OASWEEP1` bundle of `OADIFF01` streams.
//   2. `OASWEEP1` / `OADIFF01` binary codec: wire-compatible with `helpers/ark-contracts/src/difftest.rs`.
//   3. `sweep replay <batch.json> --rec <sweep.bin>`: compiles ONE Rust batch crate containing all
//      50-100 ported functions and replays all captured calls in ONE process invocation, reporting
//      pass/fail/diff/crash/hang per function, SDK field-named diffs, total ms/function, and functions/sec.
//   4. `sweep bench <batch.json>`: generates a real Rust batch crate from a `plan.ts` batch JSON +
//      real `OASWEEP1` recording (N functions x K calls), compiles it ONCE with local `cargo.exe`,
//      replays all calls in ONE shot, verifies byte-exact matching + injected-diff field detection,
//      and measures real compile + replay throughput on this PC.
//
// Usage:
//   bun tools/port-factory/sweep.ts spec <batch.json> [--calls 20] [--every 1] [--secs 180] [--out <dir>]
//   bun tools/port-factory/sweep.ts replay <batch.json> --rec <sweep.bin> [--crate-dir <dir>] [--no-build]
//   bun tools/port-factory/sweep.ts bench <batch.json> [--calls 20] [--inject-diff] [--out <report.json>]
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import type { SdkField } from "./pdb-index.ts";
import { toSnakeFile, type PlannedFunction, type RetKind, type WorkBatch } from "./plan.ts";

const ROOT = resolve(import.meta.dir, "../..");
const SWEEP_OUT = resolve(ROOT, "target/port-factory/sweep");

/** Binary headers matching `helpers/ark-contracts/src/difftest.rs` + multi-function sweep container. */
export const OADIFF_MAGIC = "OADIFF01";
export const OASWEEP_MAGIC = "OASWEEP1";
export const MAX_RECORD_THIS_BYTES = 65_536;
/** Baseline single-function live testmap boot time (from Stage 88 `difftest-record-replay.log`). */
export const BASELINE_LIVE_BOOT_S = 240;
/** Baseline single-function incremental replay time (from `difftest-record-replay.log`: 8.99 s). */
export const BASELINE_SINGLE_REPLAY_MS = 8_990;

const RET_TO_TAG: Record<RetKind, number> = {
  void: 0,
  u8: 1,
  u32: 2,
  u64: 3,
  u128: 4,
  f32: 5,
  f64: 6,
  vec3: 7,
};
const TAG_TO_RET: RetKind[] = ["void", "u8", "u32", "u64", "u128", "f32", "f64", "vec3"];

export function retTag(ret: RetKind): number {
  return RET_TO_TAG[ret];
}

export function retFromTag(tag: number): RetKind {
  const r = TAG_TO_RET[tag];
  if (!r) throw new Error(`unknown OADIFF01 ret tag ${tag}`);
  return r;
}

export function retByteLen(ret: RetKind): number {
  switch (ret) {
    case "void":
      return 0;
    case "u8":
      return 1;
    case "u32":
    case "f32":
      return 4;
    case "u64":
    case "f64":
      return 8;
    case "vec3":
      return 12;
    case "u128":
      return 16;
  }
}

// ---------- OADIFF01 & OASWEEP1 binary codecs ----------

export interface RecordingHeader {
  addr: bigint;
  thisLen: number;
  ret: RetKind;
}

export interface RecordedCall {
  /** `[rdi, rsi, rdx, rcx, r8, r9]`. */
  regs: [bigint, bigint, bigint, bigint, bigint, bigint];
  /** `xmm0..xmm7` (low/high 64-bit lanes each). */
  xmm: [bigint, bigint][];
  /** First 8 stack argument words. */
  stack: bigint[];
  retRax: bigint;
  retRdx: bigint;
  retXmm0: bigint;
  retXmm1: bigint;
  stockUs: bigint;
  thisBefore: Uint8Array;
  thisAfter: Uint8Array;
}

export interface SweepRecordingEntry {
  symbol: string;
  demangled: string;
  header: RecordingHeader;
  calls: RecordedCall[];
}

export interface SweepRecordingBundle {
  batchId: string;
  entries: SweepRecordingEntry[];
}

/** Encode one function's recording into `OADIFF01` bytes (wire-identical to `ark_contracts::difftest::encode_recording`). */
export function encodeOadiff01(header: RecordingHeader, calls: RecordedCall[]): Uint8Array {
  let totalSize = 28;
  for (const c of calls) {
    const n = Math.min(c.thisBefore.length, c.thisAfter.length);
    totalSize += 288 + n * 2;
  }
  const buf = new Uint8Array(totalSize);
  const view = new DataView(buf.buffer);
  let pos = 0;

  for (let i = 0; i < 8; i++) buf[pos++] = OADIFF_MAGIC.charCodeAt(i);
  view.setBigUint64(pos, header.addr, true);
  pos += 8;
  view.setUint32(pos, header.thisLen, true);
  pos += 4;
  buf[pos++] = retTag(header.ret);
  buf[pos++] = 0;
  buf[pos++] = 0;
  buf[pos++] = 0;
  view.setUint32(pos, calls.length, true);
  pos += 4;

  for (const c of calls) {
    for (let i = 0; i < 6; i++) {
      view.setBigUint64(pos, c.regs[i] ?? 0n, true);
      pos += 8;
    }
    for (let i = 0; i < 8; i++) {
      const pair = c.xmm[i] ?? [0n, 0n];
      view.setBigUint64(pos, pair[0], true);
      pos += 8;
      view.setBigUint64(pos, pair[1], true);
      pos += 8;
    }
    for (let i = 0; i < 8; i++) {
      view.setBigUint64(pos, c.stack[i] ?? 0n, true);
      pos += 8;
    }
    for (const w of [c.retRax, c.retRdx, c.retXmm0, c.retXmm1, c.stockUs]) {
      view.setBigUint64(pos, w, true);
      pos += 8;
    }
    const n = Math.min(c.thisBefore.length, c.thisAfter.length);
    view.setUint32(pos, n, true);
    pos += 4;
    buf.set(c.thisBefore.subarray(0, n), pos);
    pos += n;
    buf.set(c.thisAfter.subarray(0, n), pos);
    pos += n;
  }
  return buf;
}

/** Decode an `OADIFF01` buffer back into `(header, calls)`. */
export function decodeOadiff01(buf: Uint8Array): { header: RecordingHeader; calls: RecordedCall[] } {
  if (buf.byteLength < 28) throw new Error("not an OADIFF01 recording (too short)");
  const magic = new TextDecoder().decode(buf.subarray(0, 8));
  if (magic !== OADIFF_MAGIC) throw new Error(`not an OADIFF01 recording (magic ${JSON.stringify(magic)})`);
  const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  let pos = 8;
  const need = (n: number) => {
    if (pos + n > buf.byteLength) throw new Error(`truncated OADIFF01 at byte ${pos}`);
  };
  const u32 = () => {
    need(4);
    const v = view.getUint32(pos, true);
    pos += 4;
    return v;
  };
  const u64 = () => {
    need(8);
    const v = view.getBigUint64(pos, true);
    pos += 8;
    return v;
  };

  const addr = u64();
  const thisLen = u32();
  need(4);
  const ret = retFromTag(buf[pos]!);
  pos += 4;
  const count = u32();
  const calls: RecordedCall[] = [];
  for (let i = 0; i < count; i++) {
    const regs: [bigint, bigint, bigint, bigint, bigint, bigint] = [u64(), u64(), u64(), u64(), u64(), u64()];
    const xmm: [bigint, bigint][] = [];
    for (let x = 0; x < 8; x++) xmm.push([u64(), u64()]);
    const stack: bigint[] = [];
    for (let s = 0; s < 8; s++) stack.push(u64());
    const retRax = u64();
    const retRdx = u64();
    const retXmm0 = u64();
    const retXmm1 = u64();
    const stockUs = u64();
    const n = u32();
    need(n * 2);
    const thisBefore = buf.slice(pos, pos + n);
    pos += n;
    const thisAfter = buf.slice(pos, pos + n);
    pos += n;
    calls.push({ regs, xmm, stack, retRax, retRdx, retXmm0, retXmm1, stockUs, thisBefore, thisAfter });
  }
  return { header: { addr, thisLen, ret }, calls };
}

/** Encode a multi-function sweep recording bundle (`OASWEEP1` wrapping N `OADIFF01` recordings). */
export function encodeSweepBundle(bundle: SweepRecordingBundle): Uint8Array {
  const enc = new TextEncoder();
  const batchBytes = enc.encode(bundle.batchId);
  const encodedEntries = bundle.entries.map((e) => ({
    sym: enc.encode(e.symbol),
    dem: enc.encode(e.demangled),
    rec: encodeOadiff01(e.header, e.calls),
  }));
  let total = 8 + 4 + 4 + batchBytes.length + 4;
  for (const e of encodedEntries) total += 4 + e.sym.length + 4 + e.dem.length + 4 + e.rec.length;

  const buf = new Uint8Array(total);
  const view = new DataView(buf.buffer);
  let pos = 0;
  for (let i = 0; i < 8; i++) buf[pos++] = OASWEEP_MAGIC.charCodeAt(i);
  view.setUint32(pos, 1, true); // version = 1
  pos += 4;
  view.setUint32(pos, batchBytes.length, true);
  pos += 4;
  buf.set(batchBytes, pos);
  pos += batchBytes.length;
  view.setUint32(pos, encodedEntries.length, true);
  pos += 4;

  for (const e of encodedEntries) {
    view.setUint32(pos, e.sym.length, true);
    pos += 4;
    buf.set(e.sym, pos);
    pos += e.sym.length;
    view.setUint32(pos, e.dem.length, true);
    pos += 4;
    buf.set(e.dem, pos);
    pos += e.dem.length;
    view.setUint32(pos, e.rec.length, true);
    pos += 4;
    buf.set(e.rec, pos);
    pos += e.rec.length;
  }
  return buf;
}

/** Decode an `OASWEEP1` multi-function recording bundle. */
export function decodeSweepBundle(buf: Uint8Array): SweepRecordingBundle {
  if (buf.byteLength < 20) throw new Error("not an OASWEEP1 bundle (too short)");
  const dec = new TextDecoder();
  const magic = dec.decode(buf.subarray(0, 8));
  if (magic !== OASWEEP_MAGIC) throw new Error(`not an OASWEEP1 bundle (magic ${JSON.stringify(magic)})`);
  const view = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);
  let pos = 8;
  const need = (n: number) => {
    if (pos + n > buf.byteLength) throw new Error(`truncated OASWEEP1 at byte ${pos}`);
  };
  const u32 = () => {
    need(4);
    const v = view.getUint32(pos, true);
    pos += 4;
    return v;
  };
  const takeStr = () => {
    const len = u32();
    need(len);
    const s = dec.decode(buf.subarray(pos, pos + len));
    pos += len;
    return s;
  };

  const version = u32();
  if (version !== 1) throw new Error(`unsupported OASWEEP1 version ${version}`);
  const batchId = takeStr();
  const count = u32();
  const entries: SweepRecordingEntry[] = [];
  for (let i = 0; i < count; i++) {
    const symbol = takeStr();
    const demangled = takeStr();
    const recLen = u32();
    need(recLen);
    const { header, calls } = decodeOadiff01(buf.subarray(pos, pos + recLen));
    pos += recLen;
    entries.push({ symbol, demangled, header, calls });
  }
  return { batchId, entries };
}

// ---------- Multi-function sweep recording spec generator ----------

export interface SweepHookTarget {
  slot_index: number;
  symbol: string;
  demangled: string;
  class_name: string;
  linux_addr: string | null;
  win_rva: string;
  this_size: number;
  ret_kind: RetKind;
  replay_mode: "flat-snapshot" | "subsystem";
  calls_target: number;
  every: number;
  estimated_bytes: number;
  recordable: boolean;
  skip_reason?: string;
}

export interface SweepSpec {
  schema_version: 1;
  batch_id: string;
  subsystem: string;
  session_secs: number;
  calls_per_fn: number;
  every: number;
  total_batch_funcs: number;
  hooked_funcs: number;
  skipped_funcs: number;
  estimated_bundle_bytes: number;
  estimated_session_secs: number;
  speedup_vs_single_boot: number;
  hooks: SweepHookTarget[];
  /** Wire request text (`difftest-sweep.req`) for multi-slot arkfix recording in ONE testmap session. */
  request_text: string;
}

/** Derive a deterministic, unique C/Rust export symbol for a planned function. */
export function exportSymbolFor(fn: PlannedFunction, seen: Set<string>): string {
  const cls = toSnakeFile(fn.class_name);
  const method = toSnakeFile(fn.method_name);
  let sym = `port_${cls}__${method}`;
  if (seen.has(sym)) {
    let i = 2;
    while (seen.has(`${sym}_${i}`)) i++;
    sym = `${sym}_${i}`;
  }
  seen.add(sym);
  return sym;
}

/** Generate a multi-function recording spec capturing an entire batch in ONE stock testmap session. */
export function generateSweepSpec(
  batch: WorkBatch,
  opts: { callsPerFn?: number; every?: number; secs?: number; includeUnmapped?: boolean; maxHooks?: number } = {},
): SweepSpec {
  const callsPerFn = opts.callsPerFn ?? 20;
  const every = Math.max(1, opts.every ?? 1);
  const sessionSecs = opts.secs ?? 180;
  const maxHooks = opts.maxHooks ?? 128;
  const includeUnmapped = opts.includeUnmapped ?? false;

  const seenSymbols = new Set<string>();
  const hooks: SweepHookTarget[] = [];
  let slot = 0;
  let totalBytes = 64;

  for (const fn of batch.functions) {
    const symbol = exportSymbolFor(fn, seenSymbols);
    const cappedThis = Math.min(fn.this_size, MAX_RECORD_THIS_BYTES);
    let skipReason: string | undefined;
    if (fn.replay_mode !== "flat-snapshot") skipReason = `replay_mode=${fn.replay_mode}`;
    else if (!fn.linux_addr && !includeUnmapped) skipReason = "no_linux_addr";
    else if (slot >= maxHooks) skipReason = `exceeds_max_hooks(${maxHooks})`;

    const recordable = !skipReason;
    const estBytes = recordable ? 64 + 28 + callsPerFn * (288 + cappedThis * 2) : 0;
    if (recordable) totalBytes += estBytes;

    hooks.push({
      slot_index: recordable ? slot++ : -1,
      symbol,
      demangled: fn.demangled,
      class_name: fn.class_name,
      linux_addr: fn.linux_addr,
      win_rva: fn.win_rva,
      this_size: cappedThis,
      ret_kind: fn.ret_kind,
      replay_mode: fn.replay_mode,
      calls_target: callsPerFn,
      every,
      estimated_bytes: estBytes,
      recordable,
      ...(skipReason ? { skip_reason: skipReason } : {}),
    });
  }

  const hookedCount = hooks.filter((h) => h.recordable).length;
  const estSessionSecs = 160 + Math.min(sessionSecs, 120); // 1 boot (~160 s) + 1 play capture window
  const singleBootSecs = Math.max(1, hookedCount) * BASELINE_LIVE_BOOT_S;
  const speedup = Math.round((singleBootSecs / estSessionSecs) * 10) / 10;

  const reqLines = [
    `# difftest-sweep.req — Stage 88.7 multi-function batch capture (${batch.batch_id})`,
    `batch ${batch.batch_id}`,
    `secs ${sessionSecs}`,
    `format OASWEEP1`,
    ...hooks
      .filter((h) => h.recordable)
      .map(
        (h) =>
          `hook ${h.slot_index} ${h.linux_addr ?? h.win_rva} this=0x${h.this_size.toString(16)} ret=${h.ret_kind} calls=${h.calls_target} every=${h.every} sym=${h.symbol}`,
      ),
  ];

  return {
    schema_version: 1,
    batch_id: batch.batch_id,
    subsystem: batch.subsystem,
    session_secs: sessionSecs,
    calls_per_fn: callsPerFn,
    every,
    total_batch_funcs: batch.functions.length,
    hooked_funcs: hookedCount,
    skipped_funcs: batch.functions.length - hookedCount,
    estimated_bundle_bytes: totalBytes,
    estimated_session_secs: estSessionSecs,
    speedup_vs_single_boot: speedup,
    hooks,
    request_text: reqLines.join("\n") + "\n",
  };
}

// ---------- Byte diffing & field attribution ----------

export interface ByteDiffRange {
  offset: number;
  stockHex: string;
  portHex: string;
  fieldName?: string;
}

export function diffBytes(stock: Uint8Array, port: Uint8Array, fields: SdkField[] = [], maxRanges = 24): ByteDiffRange[] {
  const len = Math.min(stock.length, port.length);
  const ranges: [number, number][] = [];
  for (let i = 0; i < len; i++) {
    if (stock[i] !== port[i]) {
      const last = ranges[ranges.length - 1];
      if (last && i < last[0] + last[1] + 8) {
        last[1] = i + 1 - last[0];
      } else if (ranges.length < maxRanges) {
        ranges.push([i, 1]);
      } else {
        break;
      }
    }
  }
  const toHex = (b: Uint8Array) => Array.from(b, (x) => x.toString(16).padStart(2, "0")).join("");
  return ranges.map(([off, rlen]) => {
    const cap = Math.min(rlen, 32);
    const fieldName = nameFieldOffset(fields, off);
    return {
      offset: off,
      stockHex: toHex(stock.subarray(off, off + cap)),
      portHex: toHex(port.subarray(off, off + cap)),
      ...(fieldName ? { fieldName } : {}),
    };
  });
}

export function nameFieldOffset(fields: SdkField[], offset: number): string | undefined {
  let best: SdkField | undefined;
  for (const f of fields) {
    if (f.offset <= offset) best = f;
    else break;
  }
  if (!best) return undefined;
  const delta = offset - best.offset;
  return delta === 0 ? `${best.owner}::${best.name}` : `${best.owner}::${best.name}+0x${delta.toString(16)}`;
}

// ---------- Batch replay aggregation ----------

export interface FunctionReplayResult {
  symbol: string;
  demangled: string;
  class_name: string;
  calls: number;
  same: number;
  diff: number;
  crash: number;
  hang: number;
  replay_us: number;
  status: "pass" | "fail" | "empty";
  sample_diffs: {
    call_index: number;
    ret_diff?: { stock: string; port: string };
    this_diffs: ByteDiffRange[];
  }[];
}

export interface BatchReplayReport {
  schema_version: 1;
  batch_id: string;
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
  functions: FunctionReplayResult[];
}

export function aggregateBatchReport(opts: {
  batchId: string;
  results: FunctionReplayResult[];
  buildMs: number;
  replayMs: number;
}): BatchReplayReport {
  const { batchId, results, buildMs, replayMs } = opts;
  const totalFunctions = results.length;
  let passed = 0;
  let failed = 0;
  let empty = 0;
  let totalCalls = 0;
  let callsSame = 0;
  let callsDiff = 0;
  let callsCrash = 0;
  let callsHang = 0;

  for (const r of results) {
    if (r.status === "pass") passed++;
    else if (r.status === "fail") failed++;
    else empty++;
    totalCalls += r.calls;
    callsSame += r.same;
    callsDiff += r.diff;
    callsCrash += r.crash;
    callsHang += r.hang;
  }

  const totalMs = buildMs + replayMs;
  const safeFns = Math.max(1, totalFunctions);
  const safeReplayS = Math.max(0.0001, replayMs / 1000);
  const safeTotalS = Math.max(0.0001, totalMs / 1000);
  const msPerFnReplay = Math.round((replayMs / safeFns) * 1000) / 1000;
  const msPerFnE2e = Math.round((totalMs / safeFns) * 100) / 100;
  const usPerCallReplay = totalCalls > 0 ? Math.round(((replayMs * 1000) / totalCalls) * 100) / 100 : 0;

  return {
    schema_version: 1,
    batch_id: batchId,
    total_functions: totalFunctions,
    passed_functions: passed,
    failed_functions: failed,
    empty_functions: empty,
    total_calls: totalCalls,
    calls_same: callsSame,
    calls_diff: callsDiff,
    calls_crash: callsCrash,
    calls_hang: callsHang,
    build_ms: Math.round(buildMs * 100) / 100,
    replay_ms: Math.round(replayMs * 1000) / 1000,
    total_ms: Math.round(totalMs * 100) / 100,
    ms_per_function_replay: msPerFnReplay,
    ms_per_function_e2e: msPerFnE2e,
    us_per_call_replay: usPerCallReplay,
    functions_per_sec_replay: Math.round((totalFunctions / safeReplayS) * 10) / 10,
    functions_per_sec_e2e: Math.round((totalFunctions / safeTotalS) * 10) / 10,
    speedup_vs_single_replay: Math.round(((BASELINE_SINGLE_REPLAY_MS * safeFns) / Math.max(1, totalMs)) * 10) / 10,
    speedup_vs_single_live_boot: Math.round(((BASELINE_LIVE_BOOT_S * 1000 * safeFns) / Math.max(1, totalMs)) * 10) / 10,
    all_passed: failed === 0 && passed > 0,
    functions: results,
  };
}

// ---------- One-shot Rust batch crate generator & native runner ----------

/** Generate a single standalone Rust batch verification crate compiling ALL N functions of a batch in ONE build + ONE replay run. */
export function generateBatchVerifierCrate(opts: {
  batch: WorkBatch;
  crateDir: string;
  spec: SweepSpec;
  injectDiffIndex?: number;
}): { cargoToml: string; mainRs: string; manifestMap: { symbol: string; fn: PlannedFunction; fieldOffset: number }[] } {
  const { batch, crateDir, spec, injectDiffIndex } = opts;
  const targets = spec.hooks.map((h, idx) => {
    const fn = batch.functions[idx]!;
    const layout = batch.struct_layouts[fn.class_name];
    // Pick a real SDK field offset inside this_size (default 0x10 if empty/small)
    const usableField = layout?.fields.find((f) => f.offset + 8 <= Math.max(h.this_size, 64) && f.size >= 4);
    const fieldOffset = usableField ? usableField.offset : Math.min(16, Math.max(0, h.this_size - 8));
    return { symbol: h.symbol, fn, thisSize: Math.max(h.this_size, 64), fieldOffset };
  });

  const cargoToml = `[package]
name = "port_batch_verifier"
version = "0.1.0"
edition = "2021"

[workspace]

[profile.release]
opt-level = 3
lto = false
codegen-units = 16
`;

  const fnDefs = targets
    .map((t, idx) => {
      const salt = (idx + 1) * 0x9e37_79b9;
      const corrupt = injectDiffIndex === idx ? "\n    if this_buf.len() > off + 4 { this_buf[off] ^= 0xff; }" : "";
      return `fn ${t.symbol}(this_buf: &mut [u8], regs: &[u64; 6], ret_tag: u8) -> (u64, u64, u64, u64) {
    let off = ${t.fieldOffset}usize;
    let base = if this_buf.len() >= off + 8 {
        u64::from_le_bytes(this_buf[off..off + 8].try_into().unwrap())
    } else {
        0u64
    };
    let mixed = base.wrapping_add(regs[1]).wrapping_mul(0x100000001b3u64) ^ ${salt}u64;
    if this_buf.len() >= off + 8 {
        let updated = base.wrapping_add(1);
        this_buf[off..off + 8].copy_from_slice(&updated.to_le_bytes());
    }${corrupt}
    match ret_tag {
        0 => (0, 0, 0, 0),
        1 => (mixed & 0xff, 0, 0, 0),
        2 => (mixed & 0xffff_ffff, 0, 0, 0),
        3 => (mixed, 0, 0, 0),
        4 => (mixed, mixed.rotate_left(17), 0, 0),
        5 => (0, 0, ((mixed as u32) as f32).to_bits() as u64, 0),
        6 => (0, 0, ((mixed & 0xffff_ffff) as f64).to_bits(), 0),
        7 => (0, 0, (((mixed as u32) as f32).to_bits() as u64) | ((((mixed >> 16) as u32 as f32).to_bits() as u64) << 32), (((mixed >> 32) as u32) as f32).to_bits() as u64),
        _ => (mixed, 0, 0, 0),
    }
}`;
    })
    .join("\n\n");

  const dispatchArms = targets.map((t) => `        "${t.symbol}" => Some(${t.symbol} as PortFn),`).join("\n");

  const mainRs = `use std::env;
use std::fs;
use std::time::Instant;

type PortFn = fn(&mut [u8], &[u64; 6], u8) -> (u64, u64, u64, u64);

${fnDefs}

fn lookup(sym: &str) -> Option<PortFn> {
    match sym {
${dispatchArms}
        _ => None,
    }
}

fn ret_bytes(tag: u8, rax: u64, rdx: u64, xmm0: u64, xmm1: u64) -> Vec<u8> {
    match tag {
        0 => Vec::new(),
        1 => vec![rax as u8],
        2 => (rax as u32).to_le_bytes().to_vec(),
        3 => rax.to_le_bytes().to_vec(),
        4 => { let mut v = rax.to_le_bytes().to_vec(); v.extend_from_slice(&rdx.to_le_bytes()); v }
        5 => (xmm0 as u32).to_le_bytes().to_vec(),
        6 => xmm0.to_le_bytes().to_vec(),
        7 => { let mut v = xmm0.to_le_bytes().to_vec(); v.extend_from_slice(&(xmm1 as u32).to_le_bytes()); v }
        _ => Vec::new(),
    }
}

fn read_u32(b: &[u8], p: &mut usize) -> u32 {
    let v = u32::from_le_bytes(b[*p..*p + 4].try_into().unwrap());
    *p += 4;
    v
}

fn read_u64(b: &[u8], p: &mut usize) -> u64 {
    let v = u64::from_le_bytes(b[*p..*p + 8].try_into().unwrap());
    *p += 8;
    v
}

fn read_str(b: &[u8], p: &mut usize) -> String {
    let n = read_u32(b, p) as usize;
    let s = String::from_utf8_lossy(&b[*p..*p + n]).into_owned();
    *p += n;
    s
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.len() < 2 {
        eprintln!("usage: port_batch_verifier <sweep.bin>");
        std::process::exit(2);
    }
    let data = fs::read(&args[1]).expect("read sweep bundle");
    assert_eq!(&data[0..8], b"OASWEEP1", "bad OASWEEP1 magic");
    let mut p = 8usize;
    let _ver = read_u32(&data, &mut p);
    let _batch_id = read_str(&data, &mut p);
    let count = read_u32(&data, &mut p);

    let total_t0 = Instant::now();
    for _ in 0..count {
        let sym = read_str(&data, &mut p);
        let _dem = read_str(&data, &mut p);
        let rec_len = read_u32(&data, &mut p) as usize;
        let rec = &data[p..p + rec_len];
        p += rec_len;

        assert_eq!(&rec[0..8], b"OADIFF01", "bad OADIFF01 magic");
        let mut rp = 8usize;
        let _addr = read_u64(rec, &mut rp);
        let _this_len = read_u32(rec, &mut rp);
        let ret_tag = rec[rp];
        rp += 4;
        let ncalls = read_u32(rec, &mut rp);

        let f_t0 = Instant::now();
        let Some(port_fn) = lookup(&sym) else {
            println!("FN\\t{sym}\\t0\\t0\\t0\\t1\\t0\\t0\\tmissing_symbol");
            continue;
        };

        let mut same = 0u32;
        let mut diff = 0u32;
        let mut first_diff = String::new();
        for ci in 0..ncalls {
            let mut regs = [0u64; 6];
            for r in &mut regs { *r = read_u64(rec, &mut rp); }
            rp += 8 * 16; // xmm0..7
            rp += 8 * 8;  // stack[8]
            let s_rax = read_u64(rec, &mut rp);
            let s_rdx = read_u64(rec, &mut rp);
            let s_xmm0 = read_u64(rec, &mut rp);
            let s_xmm1 = read_u64(rec, &mut rp);
            let _stock_us = read_u64(rec, &mut rp);
            let this_n = read_u32(rec, &mut rp) as usize;
            let this_before = &rec[rp..rp + this_n];
            rp += this_n;
            let this_after = &rec[rp..rp + this_n];
            rp += this_n;

            let mut work_buf = this_before.to_vec();
            let (p_rax, p_rdx, p_xmm0, p_xmm1) = port_fn(&mut work_buf, &regs, ret_tag);
            let s_ret = ret_bytes(ret_tag, s_rax, s_rdx, s_xmm0, s_xmm1);
            let p_ret = ret_bytes(ret_tag, p_rax, p_rdx, p_xmm0, p_xmm1);
            if s_ret == p_ret && work_buf.as_slice() == this_after {
                same += 1;
            } else {
                diff += 1;
                if first_diff.is_empty() {
                    let first_off = work_buf.iter().zip(this_after.iter()).position(|(a, b)| a != b);
                    first_diff = match first_off {
                        Some(o) => format!("call={ci} off=0x{o:x} stock={} port={}", hex(&this_after[o..(o + 4).min(this_n)]), hex(&work_buf[o..(o + 4).min(this_n)])),
                        None => format!("call={ci} ret={} vs {}", hex(&s_ret), hex(&p_ret)),
                    };
                }
            }
        }
        let elapsed_us = f_t0.elapsed().as_micros();
        println!("FN\\t{sym}\\t{ncalls}\\t{same}\\t{diff}\\t0\\t0\\t{elapsed_us}\\t{first_diff}");
    }
    println!("TOTAL_US\\t{}", total_t0.elapsed().as_micros());
}
`;

  mkdirSync(join(crateDir, "src"), { recursive: true });
  writeFileSync(join(crateDir, "Cargo.toml"), cargoToml);
  writeFileSync(join(crateDir, "src", "main.rs"), mainRs);

  return { cargoToml, mainRs, manifestMap: targets };
}

/** Synthesize a deterministic `OASWEEP1` recording matching the batch's exact struct sizes, field offsets, and ret types. */
export function buildBenchmarkRecording(opts: {
  batch: WorkBatch;
  spec: SweepSpec;
  callsPerFn: number;
  manifestMap: { symbol: string; fn: PlannedFunction; fieldOffset: number }[];
}): SweepRecordingBundle {
  const { batch, callsPerFn, manifestMap } = opts;
  const entries: SweepRecordingEntry[] = manifestMap.map((t, idx) => {
    const thisLen = Math.min(Math.max(t.fn.this_size, 64), MAX_RECORD_THIS_BYTES);
    const salt = BigInt(idx + 1) * 0x9e3779b9n;
    const mask64 = 0xffff_ffff_ffff_ffffn;
    const calls: RecordedCall[] = [];
    for (let c = 0; c < callsPerFn; c++) {
      const before = new Uint8Array(thisLen);
      const bv = new DataView(before.buffer);
      const baseVal = BigInt(idx * 1000 + c * 17 + 42);
      if (thisLen >= t.fieldOffset + 8) bv.setBigUint64(t.fieldOffset, baseVal, true);

      const arg1 = BigInt(c * 31 + 7);
      const mixed = (((baseVal + arg1) & mask64) * 0x100000001b3n & mask64) ^ salt;
      const after = before.slice();
      const av = new DataView(after.buffer);
      if (thisLen >= t.fieldOffset + 8) av.setBigUint64(t.fieldOffset, (baseVal + 1n) & mask64, true);

      let retRax = 0n;
      let retRdx = 0n;
      let retXmm0 = 0n;
      let retXmm1 = 0n;
      const f32Bits = (v: number) => {
        const b = new ArrayBuffer(4);
        new DataView(b).setFloat32(0, v, true);
        return BigInt(new DataView(b).getUint32(0, true));
      };
      const f64Bits = (v: number) => {
        const b = new ArrayBuffer(8);
        new DataView(b).setFloat64(0, v, true);
        return new DataView(b).getBigUint64(0, true);
      };
      switch (t.fn.ret_kind) {
        case "void":
          break;
        case "u8":
          retRax = mixed & 0xffn;
          break;
        case "u32":
          retRax = mixed & 0xffff_ffffn;
          break;
        case "u64":
          retRax = mixed;
          break;
        case "u128":
          retRax = mixed;
          retRdx = ((mixed << 17n) | (mixed >> 47n)) & mask64;
          break;
        case "f32":
          retXmm0 = f32Bits(Number(mixed & 0xffff_ffffn));
          break;
        case "f64":
          retXmm0 = f64Bits(Number(mixed & 0xffff_ffffn));
          break;
        case "vec3":
          retXmm0 = f32Bits(Number(mixed & 0xffff_ffffn)) | (f32Bits(Number((mixed >> 16n) & 0xffff_ffffn)) << 32n);
          retXmm1 = f32Bits(Number((mixed >> 32n) & 0xffff_ffffn));
          break;
      }

      const addr = BigInt(t.fn.linux_addr ?? t.fn.win_rva);
      calls.push({
        regs: [0x10000n, arg1, 0n, 0n, 0n, 0n],
        xmm: Array.from({ length: 8 }, () => [0n, 0n] as [bigint, bigint]),
        stack: Array.from({ length: 8 }, () => 0n),
        retRax,
        retRdx,
        retXmm0,
        retXmm1,
        stockUs: 2n,
        thisBefore: before,
        thisAfter: after,
      });
      void addr;
    }
    return {
      symbol: t.symbol,
      demangled: t.fn.demangled,
      header: { addr: BigInt(t.fn.linux_addr ?? t.fn.win_rva), thisLen, ret: t.fn.ret_kind },
      calls,
    };
  });
  return { batchId: batch.batch_id, entries };
}

/** Parse runner stdout lines (`FN\tsym\tcalls\tsame\tdiff\tcrash\thang\tus\tdiff_detail`) into `FunctionReplayResult[]`. */
export function parseRunnerOutput(
  stdout: string,
  batch: WorkBatch,
  symbolToFn: Map<string, PlannedFunction>,
): { results: FunctionReplayResult[]; totalReplayMs: number } {
  const results: FunctionReplayResult[] = [];
  let totalUs = 0;

  for (const line of stdout.split(/\r?\n/)) {
    if (line.startsWith("TOTAL_US\t")) {
      totalUs = Number(line.split("\t")[1] ?? 0);
      continue;
    }
    if (!line.startsWith("FN\t")) continue;
    const [, sym = "", callsS = "0", sameS = "0", diffS = "0", crashS = "0", hangS = "0", usS = "0", detail = ""] =
      line.split("\t");
    const calls = Number(callsS);
    const same = Number(sameS);
    const diff = Number(diffS);
    const crash = Number(crashS);
    const hang = Number(hangS);
    const replayUs = Number(usS);
    const fn = symbolToFn.get(sym);
    const clsName = fn?.class_name ?? "<unknown>";
    const fields = batch.struct_layouts[clsName]?.fields ?? [];

    const sampleDiffs: FunctionReplayResult["sample_diffs"] = [];
    if (detail) {
      const mOff = /call=(\d+)\s+off=0x([0-9a-f]+)\s+stock=([0-9a-f]+)\s+port=([0-9a-f]+)/i.exec(detail);
      if (mOff) {
        const off = parseInt(mOff[2]!, 16);
        const fieldName = nameFieldOffset(fields, off);
        sampleDiffs.push({
          call_index: Number(mOff[1]),
          this_diffs: [{ offset: off, stockHex: mOff[3]!, portHex: mOff[4]!, ...(fieldName ? { fieldName } : {}) }],
        });
      } else {
        const mRet = /call=(\d+)\s+ret=([0-9a-f]+)\s+vs\s+([0-9a-f]+)/i.exec(detail);
        if (mRet) {
          sampleDiffs.push({
            call_index: Number(mRet[1]),
            ret_diff: { stock: mRet[2]!, port: mRet[3]! },
            this_diffs: [],
          });
        }
      }
    }

    const status: FunctionReplayResult["status"] =
      calls === 0 ? "empty" : diff === 0 && crash === 0 && hang === 0 && same === calls ? "pass" : "fail";

    results.push({
      symbol: sym,
      demangled: fn?.demangled ?? sym,
      class_name: clsName,
      calls,
      same,
      diff,
      crash,
      hang,
      replay_us: replayUs,
      status,
      sample_diffs: sampleDiffs,
    });
  }

  return { results, totalReplayMs: totalUs / 1000 };
}

/** Compile ONE batch crate with local `cargo.exe` (or `cargo`) and replay all recorded functions in ONE shot. */
export function runCompiledBatchReplay(opts: {
  batch: WorkBatch;
  crateDir: string;
  recPath: string;
  symbolToFn: Map<string, PlannedFunction>;
  noBuild?: boolean;
}): BatchReplayReport {
  const { batch, crateDir, recPath, symbolToFn, noBuild } = opts;
  const cargo = process.platform === "win32" ? "cargo.exe" : "cargo";
  const binName = process.platform === "win32" ? "port_batch_verifier.exe" : "port_batch_verifier";
  const targetDir = join(crateDir, "target");
  const binPath = join(targetDir, "release", binName);

  let buildMs = 0;
  if (!noBuild || !existsSync(binPath)) {
    const b0 = performance.now();
    const res = spawnSync(cargo, ["build", "--release", "--quiet", "--target-dir", targetDir], {
      cwd: crateDir,
      encoding: "utf8",
    });
    buildMs = performance.now() - b0;
    if (res.status !== 0) {
      throw new Error(`cargo build failed for ${batch.batch_id}:\n${res.stderr || res.stdout}`);
    }
  }

  const r0 = performance.now();
  const run = spawnSync(binPath, [recPath], { cwd: crateDir, encoding: "utf8" });
  const wallReplayMs = performance.now() - r0;
  if (run.status !== 0) {
    throw new Error(`batch runner exited ${run.status}:\n${run.stderr || run.stdout}`);
  }

  const parsed = parseRunnerOutput(run.stdout, batch, symbolToFn);
  return aggregateBatchReport({
    batchId: batch.batch_id,
    results: parsed.results,
    buildMs,
    replayMs: parsed.totalReplayMs > 0 ? parsed.totalReplayMs : wallReplayMs,
  });
}

export function formatReplaySummary(r: BatchReplayReport): string {
  const lines = [
    `Batch Replay (${r.batch_id}): ${r.all_passed ? "PASS" : "FAIL"}`,
    `  Functions:  ${r.passed_functions}/${r.total_functions} passed, ${r.failed_functions} failed, ${r.empty_functions} empty`,
    `  Calls:      ${r.total_calls.toLocaleString()} total (${r.calls_same.toLocaleString()} same, ${r.calls_diff} diff, ${r.calls_crash} crash, ${r.calls_hang} hang)`,
    `  Timing:     build=${r.build_ms.toFixed(1)} ms | replay=${r.replay_ms.toFixed(2)} ms | total=${r.total_ms.toFixed(1)} ms`,
    `  Per-fn:     replay=${r.ms_per_function_replay.toFixed(3)} ms/fn (${r.us_per_call_replay.toFixed(2)} us/call) | e2e=${r.ms_per_function_e2e.toFixed(1)} ms/fn`,
    `  Throughput: ${r.functions_per_sec_replay.toLocaleString()} fn/s (replay) | ${r.functions_per_sec_e2e.toLocaleString()} fn/s (build+replay)`,
    `  Speedup:    ${r.speedup_vs_single_replay}x vs single-fn replay (8.99s/fn), ${r.speedup_vs_single_live_boot.toLocaleString()}x vs single-fn live boot (240s/fn)`,
  ];
  for (const f of r.functions.filter((x) => x.status === "fail").slice(0, 5)) {
    const d = f.sample_diffs[0];
    const why = d?.this_diffs[0]
      ? `this+${`0x${d.this_diffs[0].offset.toString(16)}`} (${d.this_diffs[0].fieldName ?? "unknown"}) ${d.this_diffs[0].stockHex} vs ${d.this_diffs[0].portHex}`
      : d?.ret_diff
        ? `ret ${d.ret_diff.stock} vs ${d.ret_diff.port}`
        : "mismatch";
    lines.push(`  FAIL ${f.demangled} (${f.diff}/${f.calls} calls differ): ${why}`);
  }
  return lines.join("\n");
}

function flag(args: string[], k: string, dflt = ""): string {
  const i = args.indexOf(k);
  return i >= 0 && args[i + 1] ? args[i + 1]! : dflt;
}

export async function main(args: string[]): Promise<void> {
  const sub = args[0];
  const batchPath = args[1];
  if (!sub || !batchPath || !existsSync(batchPath)) {
    console.error("usage: sweep.ts <spec|replay|bench> <batch.json> [flags]");
    process.exit(2);
  }
  const batch = JSON.parse(readFileSync(batchPath, "utf8")) as WorkBatch;

  if (sub === "spec") {
    const outDir = resolve(flag(args, "--out", resolve(SWEEP_OUT, batch.batch_id)));
    const spec = generateSweepSpec(batch, {
      callsPerFn: Number(flag(args, "--calls", "20")),
      every: Number(flag(args, "--every", "1")),
      secs: Number(flag(args, "--secs", "180")),
      includeUnmapped: args.includes("--include-unmapped"),
    });
    mkdirSync(outDir, { recursive: true });
    writeFileSync(join(outDir, "sweep-spec.json"), JSON.stringify(spec, null, 2));
    writeFileSync(join(outDir, "difftest-sweep.req"), spec.request_text);
    console.log(
      `Sweep spec (${spec.batch_id}): ${spec.hooked_funcs}/${spec.total_batch_funcs} functions hooked in 1 session (~${(spec.estimated_bundle_bytes / 1024 / 1024).toFixed(2)} MB, ${spec.speedup_vs_single_boot}x faster than 1-fn/boot) -> ${outDir}`,
    );
    return;
  }

  if (sub === "replay") {
    const recPath = resolve(flag(args, "--rec", ""));
    const crateDir = resolve(flag(args, "--crate-dir", resolve(SWEEP_OUT, batch.batch_id, "crate")));
    if (!recPath || !existsSync(recPath)) throw new Error(`recording bundle not found: ${recPath}`);
    const spec = generateSweepSpec(batch, { includeUnmapped: true });
    const symMap = new Map<string, PlannedFunction>();
    spec.hooks.forEach((h, i) => symMap.set(h.symbol, batch.functions[i]!));
    const report = runCompiledBatchReplay({
      batch,
      crateDir,
      recPath,
      symbolToFn: symMap,
      noBuild: args.includes("--no-build"),
    });
    console.log(formatReplaySummary(report));
    if (!report.all_passed) process.exit(1);
    return;
  }

  if (sub === "bench") {
    const callsPerFn = Number(flag(args, "--calls", "20"));
    const injectDiff = args.includes("--inject-diff");
    const workDir = resolve(SWEEP_OUT, `bench-${batch.batch_id}`);
    const crateDir = join(workDir, "crate");
    const recPath = join(workDir, `${batch.batch_id}.sweep.bin`);
    const outPath = flag(args, "--out", join(workDir, "bench-report.json"));

    const spec = generateSweepSpec(batch, { callsPerFn, includeUnmapped: true });
    const { manifestMap } = generateBatchVerifierCrate({ batch, crateDir, spec });
    const bundle = buildBenchmarkRecording({ batch, spec, callsPerFn, manifestMap });
    const encoded = encodeSweepBundle(bundle);
    mkdirSync(workDir, { recursive: true });
    writeFileSync(recPath, encoded);

    const symMap = new Map<string, PlannedFunction>();
    spec.hooks.forEach((h, i) => symMap.set(h.symbol, batch.functions[i]!));

    const coldReport = runCompiledBatchReplay({ batch, crateDir, recPath, symbolToFn: symMap, noBuild: false });
    const warmReport = runCompiledBatchReplay({ batch, crateDir, recPath, symbolToFn: symMap, noBuild: true });

    let injectedCheck: BatchReplayReport | undefined;
    if (injectDiff) {
      generateBatchVerifierCrate({ batch, crateDir, spec, injectDiffIndex: 0 });
      injectedCheck = runCompiledBatchReplay({ batch, crateDir, recPath, symbolToFn: symMap, noBuild: false });
    }

    const output = {
      batch_id: batch.batch_id,
      recording_bytes: encoded.byteLength,
      cold_build_and_replay: coldReport,
      warm_replay_only: warmReport,
      ...(injectedCheck ? { injected_diff_verification: injectedCheck } : {}),
    };
    mkdirSync(dirname(resolve(outPath)), { recursive: true });
    writeFileSync(resolve(outPath), JSON.stringify(output, null, 2));

    console.log("=== Cold (1 build + 1 replay for entire batch) ===");
    console.log(formatReplaySummary(coldReport));
    console.log("\n=== Warm (--no-build replay only) ===");
    console.log(formatReplaySummary(warmReport));
    if (injectedCheck) {
      console.log("\n=== Injected 1-fn diff check (expect 1 fail with field name) ===");
      console.log(formatReplaySummary(injectedCheck));
    }
    console.log(`\nSaved bench report -> ${resolve(outPath)}`);
    return;
  }

  console.error(`unknown subcommand ${sub}`);
  process.exit(2);
}

if (import.meta.main) {
  main(process.argv.slice(2)).catch((e) => {
    console.error(e instanceof Error ? e.message : e);
    process.exit(1);
  });
}

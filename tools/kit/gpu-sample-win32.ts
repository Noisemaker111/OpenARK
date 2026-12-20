import { isMainThread, Worker, workerData } from "node:worker_threads";
import { processMeter } from "./process-sample-win32.ts";

type Interval = { ms: number; busy3dPct: number | null; copyPct: number | null };
type Result = Omit<Interval, "ms"> & { samples: number; reason?: string };

// Win64 PDH_FMT_COUNTERVALUE_ITEM_W: name pointer, status, padding, double.
// Decode only in-buffer strings, never dereference a pointer from a provider.
export function gpuInterval(pid: number, ms: number, data: Buffer, address: number, count: number): Interval {
  const stride = 24;
  if (count * stride > data.length || !(ms > 0 && Number.isFinite(ms))) throw Error("Invalid GPU counter array or interval");
  const result: Interval = { ms, busy3dPct: null, copyPct: null };
  for (let i = 0; i < count * stride; i += stride) {
    const start = Number(data.readBigUInt64LE(i)) - address;
    if (start < count * stride || start >= data.length || start % 2) throw Error("Invalid GPU instance pointer");
    const name = data.toString("utf16le", start, start + 512).split("\0", 2);
    if (name.length !== 2) throw Error("Unterminated GPU instance");
    const match = /^pid_(\d+)_luid_0x[\da-f]+_0x[\da-f]+_phys_\d+_eng_\d+_engtype_(3d|copy)$/i.exec(name[0]);
    if (!match || match[1] !== String(pid)) continue;
    const key = match[2].toLowerCase() === "3d" ? "busy3dPct" : "copyPct";
    const pct = data.readDoubleLE(i + 16);
    // PDH_CSTATUS_VALID_DATA or PDH_CSTATUS_NEW_DATA only.
    if (data.readUInt32LE(i + 8) > 1 || !(pct >= 0 && pct <= 100)) throw Error("Invalid GPU counter value");
    result[key] = Math.max(result[key] ?? 0, pct);
  }
  return result;
}

// Engines may run concurrently. Take the busiest of each type per interval,
// then time-weight those peaks (the last walk interval can be very short).
export function gpuSummary(intervals: Interval[], error?: string): Result {
  const ms = intervals.reduce((sum, row) => sum + row.ms, 0);
  function mean(key: "busy3dPct" | "copyPct") {
    if (error || !ms) return null;
    let sum = 0;
    for (const row of intervals) {
      const pct = row[key];
      if (pct === null) return null; // Missing coverage is different from measured idle.
      sum += pct * row.ms;
    }
    return sum / ms;
  }
  const busy3dPct = mean("busy3dPct"), copyPct = mean("copyPct");
  const samples = busy3dPct === null && copyPct === null ? 0 : intervals.length;
  const reason = error ?? (!samples ? "No complete PID GPU counters" :
    busy3dPct === null ? "Incomplete 3D counters" : copyPct === null ? "Incomplete copy counters" : undefined);
  return { samples, busy3dPct, copyPct, ...(reason && { reason }) };
}

function collect(pid: number, next: (sample?: Interval) => boolean) {
  const { dlopen, ptr } = require("bun:ffi") as typeof import("bun:ffi");
  const dll = dlopen("pdh.dll", {
    PdhOpenQueryW: { args: ["ptr", "u64", "ptr"], returns: "u32" },
    PdhAddEnglishCounterW: { args: ["u64", "ptr", "u64", "ptr"], returns: "u32" },
    PdhCollectQueryData: { args: ["u64"], returns: "u32" },
    PdhGetFormattedCounterArrayW: { args: ["u64", "u32", "ptr", "ptr", "ptr"], returns: "u32" },
    PdhCloseQuery: { args: ["u64"], returns: "u32" },
  });
  const pdh = dll.symbols;
  const handles = new BigUint64Array(2);
  let owner: ReturnType<typeof processMeter> | undefined;
  function check(op: string, status: number) {
    if (status) throw Error(op + " failed (PDH 0x" + status.toString(16) + ")");
  }
  try {
    owner = processMeter(pid);
    const path = Buffer.from("\\GPU Engine(pid_" + pid + "_*)\\Utilization Percentage\0", "utf16le");
    check("Open", pdh.PdhOpenQueryW(null, 0n, ptr(handles)));
    check("Add GPU Engine", pdh.PdhAddEnglishCounterW(handles[0], ptr(path), 0n, ptr(handles, 8)));
    const data = Buffer.alloc(128 * 1024); // Fixed cap. PDH_MORE_DATA fails closed.
    const sizes = new Uint32Array(2);
    check("Prime", pdh.PdhCollectQueryData(handles[0]));
    let last = performance.now();
    let sample: Interval | undefined;
    while (next(sample)) {
      check("Collect", pdh.PdhCollectQueryData(handles[0]));
      const now = performance.now();
      owner.read(); // Check the original process handle after collection, even if the PID was recycled.
      sizes[0] = data.length;
      const format = 0x200 | 0x8000; // PDH_FMT_DOUBLE | PDH_FMT_NOCAP100
      check("Format", pdh.PdhGetFormattedCounterArrayW(handles[1], format, ptr(sizes), ptr(sizes, 4), ptr(data)));
      sample = gpuInterval(pid, now - last, data.subarray(0, sizes[0]), ptr(data), sizes[1]);
      last = now;
    }
  } finally {
    if (handles[0]) pdh.PdhCloseQuery(handles[0]);
    dll.close();
    owner?.close();
  }
}

// PDH has no synchronous timeout. Keep the query in one worker and bound
// the caller's wait, including setup. Only one request can be outstanding.
const READY = 0, REQUEST = 1, STOP = 2, FAILED = 3;
if (!isMainThread && workerData?.gpuState) {
  const state: Int32Array = workerData.gpuState;
  const values = new Float64Array(state.buffer, 8, 3);
  try {
    collect(workerData.pid, (row) => {
      if (row) values.set([row.ms, row.busy3dPct ?? NaN, row.copyPct ?? NaN]);
      if (Atomics.compareExchange(state, 0, REQUEST, READY) !== REQUEST) return false;
      Atomics.notify(state, 0);
      Atomics.wait(state, 0, READY);
      return Atomics.load(state, 0) === REQUEST;
    });
  } catch (e) {
    Buffer.from(state.buffer, 8).write(String(e));
    Atomics.store(state, 0, FAILED);
    Atomics.notify(state, 0);
  }
}

/** Prime before starting movement (cold PDH setup can take hundreds of ms).
 * Call read() at each sample boundary and close() in finally. */
export function gpuMeter(pid: number, readTimeoutMs = 20) {
  const state = new Int32Array(new SharedArrayBuffer(512), 0, 1);
  const values = new Float64Array(state.buffer, 8, 3);
  const intervals: Interval[] = [];
  let result: Result | undefined;
  function close(reason?: string) {
    Atomics.store(state, 0, STOP);
    Atomics.notify(state, 0);
    return result ??= gpuSummary(intervals, reason);
  }
  function wait(phase: string, ms: number) {
    if (Atomics.wait(state, 0, REQUEST, ms) === "timed-out") close("GPU counter " + phase + " timed out after " + ms + " ms");
    else if (Atomics.load(state, 0) === FAILED) close(Buffer.from(state.buffer, 8).toString().split("\0")[0]);
  }
  if (!Number.isInteger(pid) || pid <= 0 || pid > 0xffffffff) close("Invalid PID");
  else if (process.platform !== "win32" || process.arch !== "x64") close("Requires Win64 PDH");
  else {
    try {
      Atomics.store(state, 0, REQUEST);
      const worker = new Worker(import.meta.path, { workerData: { pid, gpuState: state } });
      worker.on("error", (e) => close(String(e)));
      worker.unref();
      wait("setup", 1500);
    } catch (e) {
      close(String(e));
    }
  }
  return {
    read() {
      if (result) return;
      Atomics.store(state, 0, REQUEST);
      Atomics.notify(state, 0);
      wait("read", readTimeoutMs);
      if (!result) intervals.push({
        ms: values[0],
        busy3dPct: Number.isNaN(values[1]) ? null : values[1],
        copyPct: Number.isNaN(values[2]) ? null : values[2],
      });
    },
    sampledMs: () => intervals.reduce((sum, row) => sum + row.ms, 0),
    close: () => close(),
  };
}

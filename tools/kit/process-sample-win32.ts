// Read a single process handle for the entire window, even if Windows recycles its PID.
// I/O counters include cached file and device I/O. They do not measure physical disk.
export function processMeter(pid: number) {
  const { dlopen, ptr } = require("bun:ffi") as typeof import("bun:ffi");
  const dll = dlopen("kernel32.dll", {
    OpenProcess: { args: ["u32", "i32", "u32"], returns: "u64" },
    CloseHandle: { args: ["u64"], returns: "i32" },
    GetProcessTimes: { args: ["u64", "ptr", "ptr", "ptr", "ptr"], returns: "i32" },
    GetProcessIoCounters: { args: ["u64", "ptr"], returns: "i32" },
    K32GetProcessMemoryInfo: { args: ["u64", "ptr", "u32"], returns: "i32" },
  });
  const k = dll.symbols;
  const handle = k.OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
  if (!handle) {
    dll.close();
    throw new Error("Cannot open process " + pid);
  }
  const times = new BigUint64Array(4);
  const io = new BigUint64Array(6);
  const memory = new BigUint64Array(10); // PROCESS_MEMORY_COUNTERS_EX on Win64
  memory[0] = BigInt(memory.byteLength);
  return {
    read() {
      if (
        !k.GetProcessTimes(handle, ptr(times), ptr(times, 8), ptr(times, 16), ptr(times, 24)) ||
        times[1] !== 0n ||
        !k.GetProcessIoCounters(handle, ptr(io)) ||
        !k.K32GetProcessMemoryInfo(handle, ptr(memory), memory.byteLength)
      ) {
        throw new Error("Cannot sample live process " + pid);
      }
      return {
        ms: performance.now(),
        cpu: Number(times[2] + times[3]) / 1e7,
        ws: Number(memory[2]),
        peak: Number(memory[1]),
        privateBytes: Number(memory[9]),
        read: Number(io[3]),
        written: Number(io[4]),
      };
    },
    close() {
      k.CloseHandle(handle);
      dll.close();
    },
  };
}

export type ProcessSample = ReturnType<ReturnType<typeof processMeter>["read"]>;

// Whole-machine CPU accounting for a benchmark interval. Kernel time includes
// idle. Read at the interval boundaries only, independently of the game PID.
export function systemCpu() {
  const { dlopen, ptr } = require("bun:ffi") as typeof import("bun:ffi");
  const lib = dlopen("kernel32.dll", {
    GetSystemTimes: { args: ["ptr","ptr","ptr"], returns: "i32" },
  });
  try {
    const times = new BigUint64Array(3);
    if (!lib.symbols.GetSystemTimes(ptr(times), ptr(times, 8), ptr(times, 16))) return null;
    return { idle: Number(times[0]), total: Number(times[1] + times[2]) };
  } finally {
    lib.close();
  }
}

type Cpu = ReturnType<typeof systemCpu>;
export function backgroundCpuPct(a: Cpu, b: Cpu, gameSeconds: number) {
  if (!a || !b || !Number.isFinite(gameSeconds) || gameSeconds < 0) return null;
  const total = b.total - a.total, idle = b.idle - a.idle;
  if (total <= 0 || idle < 0 || idle > total || gameSeconds * 1e7 > total) return null;
  return 100 * Math.max(0, total - idle - gameSeconds * 1e7) / total;
}

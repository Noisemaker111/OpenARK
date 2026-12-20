// Measure scheduled work across all surviving rig threads. Thread IDs can be reused,
// so hold each handle through both reads and report any missing coverage.
export function threadWork(pid: number) {
  const { dlopen, ptr } = require("bun:ffi") as typeof import("bun:ffi");
  const lib = dlopen("kernel32.dll", {
    CreateToolhelp32Snapshot: { args: ["u32", "u32"], returns: "u64" },
    Thread32First: { args: ["u64", "ptr"], returns: "i32" },
    Thread32Next: { args: ["u64", "ptr"], returns: "i32" },
    OpenThread: { args: ["u32", "i32", "u32"], returns: "u64" },
    GetProcessIdOfThread: { args: ["u64"], returns: "u32" },
    QueryThreadCycleTime: { args: ["u64", "ptr"], returns: "i32" },
    CloseHandle: { args: ["u64"], returns: "i32" },
  });
  const k = lib.symbols;
  const handles = new Map<number, number | bigint>();
  const before = new Map<number, bigint>();
  const value = new BigUint64Array(1);
  const read = (handle: number | bigint) => (k.QueryThreadCycleTime(handle, ptr(value)) ? value[0] : undefined);
  let missing = 0;
  const close = () => {
    for (const h of handles.values()) k.CloseHandle(h);
    handles.clear();
    lib.close();
  };
  try {
    const snapshot = k.CreateToolhelp32Snapshot(4, 0); // TH32CS_SNAPTHREAD
    if (!snapshot || BigInt(snapshot) === 0xffffffffffffffffn) throw Error("Thread snapshot failed");
    try {
      const entry = new Uint32Array(7); // THREADENTRY32
      entry[0] = entry.byteLength;
      for (let more = k.Thread32First(snapshot, ptr(entry)); more; more = k.Thread32Next(snapshot, ptr(entry))) {
        if (entry[0] < 16 || entry[3] !== pid) continue;
        const handle = k.OpenThread(0x800, 0, entry[2]);
        if (!handle) {
          missing++;
          continue;
        }
        if (k.GetProcessIdOfThread(handle) !== pid) {
          k.CloseHandle(handle);
          missing++;
          continue;
        }
        handles.set(entry[2], handle);
      }
    } finally {
      k.CloseHandle(snapshot);
    }
    if (!handles.size) throw Error("No accessible rig threads");
    for (const [id, h] of handles) {
      const cycles = read(h);
      if (cycles !== undefined) before.set(id, cycles);
      else missing++;
    }
    return {
      finish(gameTid: number, processCycles: number) {
        const rows: { id: number; cycles: number }[] = [];
        let accounted = 0;
        for (const [id, start] of before) {
          const end = read(handles.get(id)!);
          if (end === undefined || end < start) {
            missing++;
            continue;
          }
          rows.push({ id, cycles: Number(end - start) });
          accounted += Number(end - start);
        }
        return {
          gameThread: rows.find((r) => r.id === gameTid)?.cycles ?? null,
          accounted,
          missing,
          coverage: accounted / processCycles,
          threads: rows.sort((a, b) => b.cycles - a.cycles),
        };
      },
      close,
    };
  } catch (e) {
    close();
    throw e;
  }
}

// Win64 PSAPI_WORKING_SET_BLOCK. Query only page metadata, never read game contents.
// "Shared" means shareable. It does not prove the page is mapped twice.
export function workingSetPages(words: BigUint64Array) {
  const count = Number(words[0]);
  if (!Number.isSafeInteger(count) || count < 1 || count >= words.length) throw Error("Invalid working set size");
  let shared = 0,
    executable = 0,
    writable = 0,
    sharedBySeveral = 0;
  for (let i = 1; i <= count; i++) {
    const flags = Number(words[i] & 4095n);
    if (flags & 256) {
      shared++;
      if (((flags >> 5) & 7) > 1) sharedBySeveral++;
    }
    const protect = flags & 7;
    if (protect & 2) executable++;
    if (protect & 4) writable++;
  }
  return {
    totalMiB: count / 256,
    nonShareableMiB: (count - shared) / 256,
    shareableMiB: shared / 256,
    sharedBySeveralMiB: sharedBySeveral / 256,
    executableMiB: executable / 256,
    writableOrCopyOnWriteMiB: writable / 256,
  };
}

export function residentSet(pid: number) {
  if (process.arch !== "x64" || process.platform !== "win32") throw Error("Win64 only");
  const { dlopen, ptr } = require("bun:ffi") as typeof import("bun:ffi");
  const lib = dlopen("kernel32.dll", {
    OpenProcess: { args: ["u32", "i32", "u32"], returns: "u64" },
    K32QueryWorkingSet: { args: ["u64", "ptr", "u32"], returns: "i32" },
    CloseHandle: { args: ["u64"], returns: "i32" },
    GetLastError: { args: [], returns: "u32" },
  });
  const k = lib.symbols;
  const h = k.OpenProcess(0x410, 0, pid);
  try {
    if (!h) throw Error("Cannot open rig working set");
    for (let pages = 2 ** 21; pages <= 2 ** 24; pages *= 2) {
      const data = new BigUint64Array(pages + 1);
      if (k.K32QueryWorkingSet(h, ptr(data), data.byteLength)) return workingSetPages(data);
      const error = k.GetLastError();
      if (error !== 24) throw Error("QueryWorkingSet error " + error);
    }
    throw Error("Working set exceeds capture bound");
  } finally {
    if (h) k.CloseHandle(h);
    lib.close();
  }
}

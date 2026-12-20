import { expect, test } from "bun:test";
import { gpuInterval, gpuMeter, gpuSummary } from "./gpu-sample-win32.ts";

const base = 0x123456780000;
const instance = (type: string, engine = 0, pid = 42) =>
  "pid_" + pid + "_luid_0x00000000_0x0000D501_phys_0_eng_" + engine + "_engtype_" + type;

// Native PDH array with absolute pointers into the trailing UTF-16 string pool.
function interval(ms: number, ...items: [string, number, number?][]) {
  const data = Buffer.alloc(1024 * items.length);
  let offset = 24 * items.length;
  for (const [i, [name, pct, status = 0]] of items.entries()) {
    data.writeBigUInt64LE(BigInt(base + offset), i * 24);
    data.writeUInt32LE(status, i * 24 + 8);
    data.writeDoubleLE(pct, i * 24 + 16);
    offset += data.write(name + "\0", offset, "utf16le");
  }
  return gpuInterval(42, ms, data.subarray(0, offset), base, items.length);
}

test("only the exact PID and engine classes count, even with concurrent engines", () => {
  const row = interval(250,
    [instance("3D", 0, 420), 100], [instance("Copy", 0, 142), 99],
    ["other_" + instance("3D"), 97], [instance("3D_Compute"), 95],
    [instance("VideoDecode"), NaN, 0xc0000bba],
    [instance("3D"), 60], [instance("3d", 2), 75, 1],
    [instance("Copy", 3), 5], [instance("COPY", 4), 7],
  );
  expect(row).toEqual({ ms: 250, busy3dPct: 75, copyPct: 7 });
});

test("weight the busiest engine in each interval by its actual duration", () => {
  const a = interval(250, [instance("3D"), 80], [instance("3D", 1), 20], [instance("Copy"), 0]);
  const b = interval(50, [instance("3D"), 0], [instance("3D", 1), 50], [instance("Copy"), 12]);
  expect(gpuSummary([a, b])).toEqual({ samples: 2, busy3dPct: 75, copyPct: 2 });
});

test("zero is idle, missing and incomplete coverage stay unavailable", () => {
  expect(gpuSummary([])).toMatchObject({ samples: 0, busy3dPct: null, copyPct: null });
  const idle = interval(250, [instance("3D"), 0], [instance("Copy"), 0]);
  const copy = interval(250, [instance("Copy"), 30]);
  expect(gpuSummary([idle, copy])).toEqual({
    samples: 2, busy3dPct: null, copyPct: 15, reason: "Incomplete 3D counters",
  });
  expect(gpuSummary([idle, interval(250, [instance("3D", 0, 420), 50])])).toMatchObject({
    samples: 0, busy3dPct: null, copyPct: null,
  });
  expect(gpuSummary([idle], "process exited")).toEqual({
    samples: 0, busy3dPct: null, copyPct: null, reason: "process exited",
  });
});

test("reject corrupt arrays, bad statuses and impossible percentages", () => {
  expect(() => gpuInterval(42, 250, Buffer.alloc(23), base, 1)).toThrow(/array/);
  expect(() => gpuInterval(42, 250, Buffer.alloc(24), base, 1)).toThrow(/pointer/);
  expect(() => interval(250, [instance("3D"), 0, 0xc0000bba])).toThrow(/value/);
  for (const bad of [-1, 101, NaN, Infinity]) {
    expect(() => interval(250, [instance("Copy"), bad])).toThrow(/value/);
  }
});

test("invalid PIDs cannot be truncated into valid queries and close is final", () => {
  for (const pid of [0, -1, 1.5, NaN, Infinity, 2 ** 32 + 42]) {
    const meter = gpuMeter(pid);
    meter.read();
    const result = meter.close();
    expect(result).toEqual({ samples: 0, busy3dPct: null, copyPct: null, reason: "Invalid PID" });
    meter.read();
    expect(meter.close()).toBe(result);
  }
});

test("a missing process never reports the GPU load of another PID", () => {
  const meter = gpuMeter(0xffffffff);
  meter.read();
  const result = meter.close();
  expect(result).toMatchObject({ samples: 0, busy3dPct: null, copyPct: null });
  expect(result.reason).toBeTruthy();
});

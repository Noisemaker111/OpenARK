// Symbols are resolved after the walk. Group fragments of a function, but keep
// unknown addresses and samples that had no frame inside the game executable.
import { parseSymLines } from "./load-profile.ts";

export type Leaves = { samples: number; missing: number; rows: [number, number][] };

export function checkedLeaves(rows: unknown, samples: number): Leaves | undefined {
  if (rows === undefined) return undefined; // Earlier payloads only saved the top 25.
  if (!Array.isArray(rows) || !Number.isSafeInteger(samples) || samples < 0) throw Error("Invalid sample counts");
  let missing = samples;
  const seen = new Set<number>();
  const result: Leaves["rows"] = [];
  for (const row of rows) {
    if (!Array.isArray(row) || row.length !== 2) throw Error("Invalid sample row");
    const [rva, count] = row;
    if (!Number.isSafeInteger(rva) || rva < 0 || rva > 0xffffffff || seen.has(rva) ||
        !Number.isSafeInteger(count) || count < 1 || count > missing) throw Error("Inconsistent sample row");
    seen.add(rva);
    missing -= count;
    result.push([rva, count]);
  }
  return { samples, missing, rows: result };
}

const address = (n: number) => "0x" + n.toString(16);

export function groupedLeaves(data: Leaves, names: Map<string, string>) {
  const sums = new Map<string, number>();
  for (const [rva, count] of data.rows) {
    const name = names.get(address(rva))?.replace(/\+0x[0-9a-f]+$/i, "") ?? address(rva);
    sums.set(name, (sums.get(name) ?? 0) + count);
  }
  return [...sums].sort((a, b) => b[1] - a[1]).map(([name, samples]) =>
    ({ name, samples, pct: 100 * samples / data.samples }));
}

export function symbolizeLeaves(data: Leaves) {
  const names = new Map<string, string>();
  // Windows limits command line length. Keep independent batches below 8 KiB.
  for (let i = 0; i < data.rows.length; i += 600) {
    const rvas = data.rows.slice(i, i + 600).map(([rva]) => address(rva));
    const p = Bun.spawnSync(["bun.exe", "tools/openark.ts", "pdb", "client", "sym", ...rvas], {
      cwd: import.meta.dir + "/..", stdout: "pipe", stderr: "pipe",
    });
    if (p.exitCode !== 0) throw Error("Client PDB lookup failed: " + p.stderr.toString().slice(-400));
    for (const [rva, name] of parseSymLines(p.stdout.toString())) names.set(rva, name);
  }
  return { samples: data.samples, missing: data.missing, functions: groupedLeaves(data, names) };
}

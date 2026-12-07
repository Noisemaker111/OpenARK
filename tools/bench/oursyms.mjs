// Where the game thread's time goes inside our own libraries (libarkfix, liblivemods),
// by function, self and inclusive. perf can't name them: a hot-swapped library runs from
// a deleted /tmp copy. testmap-cost.sh copies each mapping out of /proc/<pid>/map_files
// and passes the maps snapshot; this names every address with addr2line on those copies.
//   node oursyms.mjs <maps-file> <symdir> <stacks-file> [top] [name-regex]
// stacks-file: `perf script -F ip` output (one address per line, a blank line per sample).
import { readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";

const [mapsFile, symdir, stacksFile, topArg] = process.argv.slice(2);
const top = Number(topArg ?? 25);
const only = process.argv[6] ? new RegExp(process.argv[6]) : null;
const ours = /arkfix|livemods/;

// Each of our libraries: its load base (the offset-0 mapping) and the address range it covers.
const libs = new Map();
for (const line of readFileSync(mapsFile, "utf8").split("\n")) {
  const f = line.trim().split(/\s+/);
  if (f.length < 6 || !ours.test(f[5])) continue;
  const [lo, hi] = f[0].split("-").map((x) => BigInt("0x" + x));
  const off = BigInt("0x" + f[2]);
  const lib = libs.get(f[5]) ?? { path: f[5], base: null, ranges: [] };
  if (off === 0n && lib.base === null) lib.base = lo;
  lib.ranges.push([lo, hi]);
  libs.set(f[5], lib);
}
const libOf = (ip) => {
  for (const l of libs.values()) for (const [lo, hi] of l.ranges) if (ip >= lo && ip < hi) return l;
  return null;
};

const samples = [];
let cur = [];
for (const line of readFileSync(stacksFile, "utf8").split("\n")) {
  const t = line.trim();
  if (!t) {
    if (cur.length) samples.push(cur);
    cur = [];
    continue;
  }
  const a = t.split(/\s+/)[0];
  if (/^[0-9a-f]+$/i.test(a)) cur.push(BigInt("0x" + a));
}
if (cur.length) samples.push(cur);

// Name every distinct address of ours in one addr2line call per library.
const want = new Map();
for (const s of samples)
  for (const ip of s) {
    const l = libOf(ip);
    if (!l) continue;
    const set = want.get(l) ?? new Set();
    set.add(ip - l.base);
    want.set(l, set);
  }
const names = new Map();
for (const [l, set] of want) {
  const addrs = [...set];
  const lib = l.path.split("/").pop().replace(/^arkfix-hot-.*/, "libarkfix").replace(/^arkfix-livemods-.*/, "liblivemods").replace(/\.so$/, "");
  const out = execFileSync("addr2line", ["-f", "-C", "-e", symdir + l.path, ...addrs.map((a) => "0x" + a.toString(16))], {
    maxBuffer: 1 << 28,
  })
    .toString()
    .split("\n");
  addrs.forEach((a, i) => {
    const fn = out[i * 2] ?? "??";
    names.set(a + l.base, `${lib}: ${fn.replace(/::h[0-9a-f]{16}$/, "")}`);
  });
}

const self = new Map(), incl = new Map();
const bump = (m, k) => m.set(k, (m.get(k) ?? 0) + 1);
for (const s of samples) {
  const leaf = names.get(s[0]);
  if (leaf) bump(self, leaf);
  for (const k of new Set(s.map((ip) => names.get(ip)).filter(Boolean))) bump(incl, k);
}
const pct = (c) => ((c * 100) / samples.length).toFixed(2).padStart(6) + "%";
const show = (title, m) => {
  console.log(`\n${title}:`);
  for (const [k, c] of [...m].filter(([k]) => !only || only.test(k)).sort((a, b) => b[1] - a[1]).slice(0, top)) console.log(`${pct(c)}  ${k}`);
};
console.log(`${samples.length} game-thread samples`);
show("ours, inclusive (function and what it calls)", incl);
show("ours, self (own code)", self);

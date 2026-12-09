// analyze-utoc.ts — Fast zero-cost UE 5.8.3 IoStore v8 (.utoc) breakdown by chunk type, folder, and compressed Oodle bytes.
import { readFileSync } from "node:fs";

const utocPath = process.argv[2] ?? "C:\\Users\\Jk101\\asa-server\\client-utoc\\ShooterGame\\Content\\Paks\\pakchunk0-Windows.utoc";
const buf = readFileSync(utocPath);
const dv = new DataView(buf.buffer, buf.byteOffset, buf.byteLength);

const version = buf[0x10];
const headerSize = dv.getUint32(0x14, true);
const entryCount = dv.getUint32(0x18, true);
const compBlockCount = dv.getUint32(0x1c, true);
const compBlockEntrySize = dv.getUint32(0x20, true);
const compMethodCount = dv.getUint32(0x24, true);
const compMethodNameLen = dv.getUint32(0x28, true);
const compBlockSize = dv.getUint32(0x2c, true);
const dirIndexSize = dv.getUint32(0x30, true);
const containerFlags = buf[0x50];
const seedCount = dv.getUint32(0x54, true);
const overflowCount = dv.getUint32(0x60, true);

console.log({
  utocPath,
  version,
  headerSize,
  entryCount,
  compBlockCount,
  compBlockSize,
  dirIndexSize,
  containerFlags: "0x" + containerFlags.toString(16),
});

let off = headerSize;
const chunkTypes = new Uint8Array(entryCount);
for (let i = 0; i < entryCount; i++) {
  chunkTypes[i] = buf[off + 11];
  off += 12;
}

const offsets = new BigUint64Array(entryCount);
const lengths = new BigUint64Array(entryCount);
let unalignedCount = 0;
for (let i = 0; i < entryCount; i++) {
  const o =
    (BigInt(buf[off]) << 32n) |
    (BigInt(buf[off + 1]) << 24n) |
    (BigInt(buf[off + 2]) << 16n) |
    (BigInt(buf[off + 3]) << 8n) |
    BigInt(buf[off + 4]);
  const l =
    (BigInt(buf[off + 5]) << 32n) |
    (BigInt(buf[off + 6]) << 24n) |
    (BigInt(buf[off + 7]) << 16n) |
    (BigInt(buf[off + 8]) << 8n) |
    BigInt(buf[off + 9]);
  offsets[i] = o;
  lengths[i] = l;
  if (o % BigInt(compBlockSize) !== 0n) unalignedCount++;
  off += 10;
}
console.log(`Unaligned chunks (offset % ${compBlockSize} != 0): ${unalignedCount} / ${entryCount}`);

off += seedCount * 4 + overflowCount * 4;

const blkCompSizes = new Uint32Array(compBlockCount);
const blkUncompSizes = new Uint32Array(compBlockCount);
const blkMethods = new Uint8Array(compBlockCount);
for (let i = 0; i < compBlockCount; i++) {
  blkCompSizes[i] = buf[off + 5] | (buf[off + 6] << 8) | (buf[off + 7] << 16);
  blkUncompSizes[i] = buf[off + 8] | (buf[off + 9] << 8) | (buf[off + 10] << 16);
  blkMethods[i] = buf[off + 11];
  off += compBlockEntrySize;
}

const methods: string[] = [];
for (let i = 0; i < compMethodCount; i++) {
  const sl = buf.subarray(off, off + compMethodNameLen);
  const z = sl.indexOf(0);
  methods.push(new TextDecoder().decode(sl.subarray(0, z >= 0 ? z : sl.length)));
  off += compMethodNameLen;
}
console.log("Compression methods:", methods);

// Parse directory index
const dirBuf = buf.subarray(off, off + dirIndexSize);
const dirDv = new DataView(dirBuf.buffer, dirBuf.byteOffset, dirBuf.byteLength);
let doff = 0;
function readFString(): string {
  const len = dirDv.getInt32(doff, true);
  doff += 4;
  if (len === 0) return "";
  if (len > 0) {
    const s = new TextDecoder().decode(dirBuf.subarray(doff, doff + len - 1));
    doff += len;
    return s;
  } else {
    const chars = -len;
    const s = new TextDecoder("utf-16le").decode(dirBuf.subarray(doff, doff + (chars - 1) * 2));
    doff += chars * 2;
    return s;
  }
}

const mountPoint = readFString();
const dirCount = dirDv.getUint32(doff, true);
doff += 4;
const dirs = new Uint32Array(dirCount * 4);
for (let i = 0; i < dirCount * 4; i++) {
  dirs[i] = dirDv.getUint32(doff, true);
  doff += 4;
}
const fileCount = dirDv.getUint32(doff, true);
doff += 4;
const files = new Uint32Array(fileCount * 3);
for (let i = 0; i < fileCount * 3; i++) {
  files[i] = dirDv.getUint32(doff, true);
  doff += 4;
}
const strCount = dirDv.getUint32(doff, true);
doff += 4;
const strings: string[] = new Array(strCount);
for (let i = 0; i < strCount; i++) strings[i] = readFString();

const idxToPath: string[] = new Array(entryCount).fill("");
const U32_MAX = 0xffffffff;
function walk(dIdx: number, prefix: string) {
  const base = dIdx * 4;
  const name = dirs[base];
  const firstChild = dirs[base + 1];
  const firstFile = dirs[base + 3];
  const cur = name !== U32_MAX ? `${prefix}${strings[name]}/` : prefix;
  let fi = firstFile;
  while (fi !== U32_MAX) {
    const fb = fi * 3;
    const fName = strings[files[fb]];
    const tocIdx = files[fb + 2];
    if (tocIdx < entryCount) idxToPath[tocIdx] = `${cur}${fName}`;
    fi = files[fb + 1];
  }
  let ci = firstChild;
  while (ci !== U32_MAX) {
    walk(ci, cur);
    ci = dirs[ci * 4 + 2];
  }
}
if (dirCount > 0) walk(0, "");
console.log(`MountPoint: "${mountPoint}", DirFiles mapped: ${fileCount}`);

// Compute EXACT compressed bytes per chunk!
const bsBig = BigInt(compBlockSize);
const chunkCompBytes = new Float64Array(entryCount);
const blkRefCount = new Uint16Array(compBlockCount);
for (let i = 0; i < entryCount; i++) {
  const len = lengths[i];
  if (len === 0n) continue;
  const fb = Number(offsets[i] / bsBig);
  const lb = Number((offsets[i] + len - 1n) / bsBig);
  for (let b = fb; b <= lb; b++) blkRefCount[b]++;
}
let sharedBlocks = 0;
for (let b = 0; b < compBlockCount; b++) if (blkRefCount[b] > 1) sharedBlocks++;
console.log(`Blocks shared by >1 chunk: ${sharedBlocks} / ${compBlockCount}`);

for (let i = 0; i < entryCount; i++) {
  const len = lengths[i];
  if (len === 0n) continue;
  const fb = Number(offsets[i] / bsBig);
  const lb = Number((offsets[i] + len - 1n) / bsBig);
  let c = 0;
  for (let b = fb; b <= lb; b++) c += blkCompSizes[b];
  chunkCompBytes[i] = c;
}

const typeNames: Record<number, string> = {
  1: "ExportBundleData",
  2: "BulkData",
  3: "OptionalBulkData",
  4: "MemoryMappedBulkData",
  5: "ScriptObjects",
  6: "ContainerHeader",
  8: "ShaderCodeLibrary",
  9: "ShaderCode",
};

const dropPrefixes = [
  "shootergame/content/maps/aberration/",
  "shootergame/content/maps/extinction/",
  "shootergame/content/maps/scorchedearth/",
  "shootergame/content/maps/genesis/",
  "shootergame/content/maps/lostcolony/",
  "shootergame/content/mods/astraeos/",
  "shootergame/content/mods/thecenter/",
  "shootergame/content/mods/ragnarok/",
  "shootergame/content/mods/valguero/",
  "shootergame/content/aberration/",
  "shootergame/content/extinction/",
  "shootergame/content/genesis/",
  "shootergame/content/genesis2/",
  "shootergame/content/lostcolony/",
  "shootergame/content/scorchedearth/",
  "shootergame/content/packs/",
  "shootergame/content/dragontopia/",
  "shootergame/content/lostisland/",
  "shootergame/content/fjordur/",
  "shootergame/content/movies/",
  "shootergame/content/waterline/asa_test_assets/",
];

function isDroppedByBaseProfile(p: string): boolean {
  const l = p.toLowerCase();
  return dropPrefixes.some((dp) => l.startsWith(dp));
}

// 1. Exact compressed breakdown by ChunkType (ALL vs BaseProfile)
const allByType = new Map<string, { n: number; uncomp: number; comp: number }>();
const islandByType = new Map<string, { n: number; uncomp: number; comp: number }>();
const islandTopDirs = new Map<string, { n: number; expComp: number; bulkComp: number; totalComp: number }>();
const islandSubDirs = new Map<string, { n: number; expComp: number; bulkComp: number; totalComp: number }>();
const bulkBuckets = [
  { label: "<= 64 KiB", max: 65536, n: 0, comp: 0 },
  { label: "64 KiB - 256 KiB", max: 262144, n: 0, comp: 0 },
  { label: "256 KiB - 1 MiB", max: 1048576, n: 0, comp: 0 },
  { label: "1 MiB - 4 MiB", max: 4194304, n: 0, comp: 0 },
  { label: "4 MiB - 16 MiB", max: 16777216, n: 0, comp: 0 },
  { label: "> 16 MiB", max: Infinity, n: 0, comp: 0 },
];

for (let i = 0; i < entryCount; i++) {
  const ct = chunkTypes[i];
  const tn = typeNames[ct] ?? `Type${ct}`;
  const u = Number(lengths[i]);
  const c = chunkCompBytes[i];
  const p = idxToPath[i];

  let a = allByType.get(tn);
  if (!a) { a = { n: 0, uncomp: 0, comp: 0 }; allByType.set(tn, a); }
  a.n++; a.uncomp += u; a.comp += c;

  if (!p || !isDroppedByBaseProfile(p)) {
    let k = islandByType.get(tn);
    if (!k) { k = { n: 0, uncomp: 0, comp: 0 }; islandByType.set(tn, k); }
    k.n++; k.uncomp += u; k.comp += c;

    const parts = p ? p.split("/") : ["<structural>"];
    const d3 = parts.slice(0, 3).join("/");
    const d4 = parts.slice(0, 4).join("/");
    for (const [map, key] of [[islandTopDirs, d3], [islandSubDirs, d4]] as const) {
      let row = map.get(key);
      if (!row) { row = { n: 0, expComp: 0, bulkComp: 0, totalComp: 0 }; map.set(key, row); }
      row.n++;
      if (ct === 1) row.expComp += c;
      else if (ct === 2) row.bulkComp += c;
      row.totalComp += c;
    }

    if (ct === 2) {
      for (const b of bulkBuckets) {
        if (u <= b.max) { b.n++; b.comp += c; break; }
      }
    }
  }
}

console.log("\n=== ALL CHUNKS (exact compressed Oodle) ===");
for (const [k, v] of allByType) {
  console.log(`  ${k.padEnd(20)} n=${String(v.n).padStart(7)}  uncomp=${(v.uncomp / 1e9).toFixed(2).padStart(7)} GB  comp=${(v.comp / 1e9).toFixed(2).padStart(7)} GB`);
}

console.log("\n=== PRIVATE ISLAND PROFILE (exact compressed Oodle) ===");
let islandTotalComp = 0;
for (const [k, v] of islandByType) {
  islandTotalComp += v.comp;
  console.log(`  ${k.padEnd(20)} n=${String(v.n).padStart(7)}  uncomp=${(v.uncomp / 1e9).toFixed(2).padStart(7)} GB  comp=${(v.comp / 1e9).toFixed(2).padStart(7)} GB`);
}
console.log(`  TOTAL ISLAND COMP: ${(islandTotalComp / 1e9).toFixed(2)} GB (${(islandTotalComp / 1073741824).toFixed(2)} GiB)`);

console.log("\n=== TOP LEVEL DIRS KEPT IN ISLAND PROFILE (top 30 by compressed bytes) ===");
const top3 = [...islandTopDirs.entries()].sort((a, b) => b[1].totalComp - a[1].totalComp).slice(0, 30);
for (const [k, v] of top3) {
  console.log(`  ${k.padEnd(46)} n=${String(v.n).padStart(6)}  exp=${(v.expComp / 1e9).toFixed(2).padStart(5)}G  bulk=${(v.bulkComp / 1e9).toFixed(2).padStart(6)}G  tot=${(v.totalComp / 1e9).toFixed(2).padStart(6)}G`);
}

console.log("\n=== DEPTH-4 DIRS KEPT IN ISLAND PROFILE (top 40 by compressed bytes) ===");
const top4 = [...islandSubDirs.entries()].sort((a, b) => b[1].totalComp - a[1].totalComp).slice(0, 40);
for (const [k, v] of top4) {
  console.log(`  ${k.padEnd(56)} n=${String(v.n).padStart(6)}  exp=${(v.expComp / 1e9).toFixed(2).padStart(5)}G  bulk=${(v.bulkComp / 1e9).toFixed(2).padStart(6)}G  tot=${(v.totalComp / 1e9).toFixed(2).padStart(6)}G`);
}

console.log("\n=== ISLAND BULKDATA SIZE DISTRIBUTION (by uncompressed chunk size) ===");
let cumComp = 0;
for (const b of bulkBuckets) {
  cumComp += b.comp;
  console.log(`  ${b.label.padEnd(20)} n=${String(b.n).padStart(6)}  comp=${(b.comp / 1e9).toFixed(2).padStart(6)} GB  cum=${(cumComp / 1e9).toFixed(2).padStart(6)} GB`);
}

#!/usr/bin/env bun
// `bun tools/workshop-unpack.ts <download> <Content/Mods> <id>`: a Workshop download as the dedicated server installs it,
// the same as ark-render/crates/panel/src/modinstall.rs (which needs the whole panel built): the `WindowsNoEditor` tree with
// each `.z` (ARK's chunked zlib) inflated, then `<id>.mod`.
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { inflateSync } from "node:zlib";

const [download, mods, id] = process.argv.slice(2);
if (!download || !mods || !id) throw new Error("usage: bun tools/workshop-unpack.ts <download> <Content/Mods> <id>");
const from = ["WindowsNoEditor", "LinuxNoEditor"].map((d) => join(download, d)).find((d) => existsSync(join(d, "mod.info")));
if (!from) throw new Error(`${id}: the download has no mod.info`);

function inflateZ(data: Buffer): Buffer {
  if (data.readBigUInt64LE(0) !== 0x9e2a83c1n) throw new Error("not an ARK .z file");
  const total = Number(data.readBigUInt64LE(24));
  const sizes: number[] = [];
  let at = 32;
  for (let sum = 0; sum < total; at += 16) {
    sizes.push(Number(data.readBigUInt64LE(at)));
    sum += Number(data.readBigUInt64LE(at + 8));
  }
  const out = Buffer.concat(sizes.map((size) => inflateSync(data.subarray(at, (at += size)))));
  if (out.length !== total) throw new Error(`.z unpacked to ${out.length} bytes, header says ${total}`);
  return out;
}

for (const file of readdirSync(from, { recursive: true, withFileTypes: true })) {
  if (!file.isFile() || file.name.endsWith(".uncompressed_size")) continue;
  const path = join(file.parentPath, file.name);
  const zipped = path.endsWith(".z");
  const to = join(mods, id, (zipped ? path.slice(0, -2) : path).slice(from.length + 1));
  mkdirSync(dirname(to), { recursive: true });
  writeFileSync(to, zipped ? inflateZ(readFileSync(path)) : readFileSync(path));
}

const info = readFileSync(join(from, "mod.info"));
const meta = existsSync(join(from, "modmeta.info")) ? readFileSync(join(from, "modmeta.info")) : null;
/** mod.info: the folder name, a count, then that many map names, each an FString. */
let at = 0;
const word = () => info.readUInt32LE((at += 4) - 4);
const text = () => {
  const n = word();
  return info.subarray(at, (at += n)).toString().replace(/\0$/, "");
};
text();
const maps = Array.from({ length: word() }, text);
const u32 = (n: number) => Buffer.from(Uint32Array.of(n).buffer);
const fstring = (s: string) => (s ? Buffer.concat([u32(Buffer.byteLength(s) + 1), Buffer.from(`${s}\0`)]) : u32(0));
const head = Buffer.alloc(8);
head.writeBigUInt64LE(BigInt(id));
writeFileSync(join(mods, `${id}.mod`), Buffer.concat([
  head, fstring(""), fstring(`../../../ShooterGame/Content/Mods/${id}`), u32(maps.length), ...maps.map(fstring),
  Buffer.from([0x33, 0xff, 0x22, 0xff, 0x02, 0x00, 0x00, 0x00, meta ? 1 : 0]), ...(meta ? [meta] : []),
]));

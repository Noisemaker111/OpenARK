// seed-slim-client.ts — Fast $0-GCP SteamPipe CDN reconstructor for the 80.54 GiB slim ASA client (pakchunk0 + pakchunk98 + pakchunk99).
// Local prep:  bun gcp-node/seed-slim-client.ts pack-meta --out-dir gcp-node/.tmp/slim-meta
// Remote VM:   bun /opt/ark-cloud-play/seed-slim-client.ts reconstruct --meta-dir /opt/ark-cloud-play/slim-meta --client-dir /opt/asa-client --orig-utoc <path> --depot-key-file /dev/shm/depot2399831.key [--concurrency 48]
import crypto from "node:crypto";
import { dlopen, FFIType, ptr } from "bun:ffi";
import {
  closeSync,
  copyFileSync,
  existsSync,
  ftruncateSync,
  mkdirSync,
  openSync,
  readFileSync,
  readSync,
  rmSync,
  statSync,
  writeFileSync,
  writeSync,
} from "node:fs";
import path from "node:path";
import { inflateRawSync } from "node:zlib";

const TOC_MAGIC = "-==--==--==--==-";
const CDN_HOSTS = [
  "https://fastly.cdn.steampipe.steamcontent.com",
  "https://google2.cdn.steampipe.steamcontent.com",
];

const VZA_DEC_C = `
#include <lzma.h>
#include <stdint.h>
#include <stddef.h>

int64_t vza_decompress_lzma_alone(const uint8_t *in_ptr, size_t in_len, uint8_t *out_ptr, size_t out_cap) {
    if (!in_ptr || !out_ptr || in_len < 13) return -1;
    lzma_stream strm = LZMA_STREAM_INIT;
    if (lzma_alone_decoder(&strm, UINT64_MAX) != LZMA_OK) return -2;
    strm.next_in = in_ptr;
    strm.avail_in = in_len;
    strm.next_out = out_ptr;
    strm.avail_out = out_cap;
    lzma_ret ret = lzma_code(&strm, LZMA_FINISH);
    size_t produced = out_cap - strm.avail_out;
    lzma_end(&strm);
    if (ret != LZMA_STREAM_END && ret != LZMA_OK) return -(int64_t)(100 + ret);
    return (int64_t)produced;
}
`;

export interface UtocCompressionBlock {
  offset: number;
  compressedSize: number;
  uncompressedSize: number;
  compressionMethodIndex: number;
}

export interface UtocOffsetLength {
  offset: number;
  length: number;
}

export interface ParsedUtoc {
  name: string;
  version: number;
  compressionBlockSize: number;
  entryCount: number;
  blockCount: number;
  chunkIdsHex: string[];
  chunkTypes: Uint8Array;
  offsetLengths: UtocOffsetLength[];
  compressionBlocks: UtocCompressionBlock[];
  virtualUcasSize: number;
}

export interface SteamChunk {
  sha: string;
  off: number;
  end: number;
  orig: number;
  comp: number;
}

export interface OverlayBlockEntry {
  target: "pak0" | "pak99";
  blockIdx: number;
  ucasOffset: number;
  compressedSize: number;
  binOffset: number;
}

export interface HeaderOverlayManifest {
  version: 1;
  pak0UcasSize: number;
  pak99UcasSize: number;
  entries: OverlayBlockEntry[];
}

function alignUp(val: number, align: number): number {
  return Math.ceil(val / align) * align;
}
function readU40BE(buf: Buffer, off: number): number {
  return buf[off] * 4294967296 + buf.readUInt32BE(off + 1);
}
function readU40LE(buf: Buffer, off: number): number {
  return buf.readUInt32LE(off) + buf[off + 4] * 4294967296;
}
function readU24LE(buf: Buffer, off: number): number {
  return buf[off] | (buf[off + 1] << 8) | (buf[off + 2] << 16);
}

export function parseUtocFile(utocPath: string): ParsedUtoc {
  const buf = readFileSync(utocPath);
  const name = path.basename(utocPath, path.extname(utocPath));
  if (buf.length < 144 || buf.subarray(0, 16).toString("ascii") !== TOC_MAGIC) {
    throw new Error(`Invalid .utoc magic in ${utocPath}`);
  }
  const version = buf[16];
  const headerSize = buf.readUInt32LE(20);
  const entryCount = buf.readUInt32LE(24);
  const blockCount = buf.readUInt32LE(28);
  const blockEntrySize = buf.readUInt32LE(32);
  const compressionBlockSize = buf.readUInt32LE(44);
  const phSeedsCount = buf.readUInt32LE(84);
  const noPhCount = buf.readUInt32LE(96);

  let off = headerSize;
  const chunkIdsHex: string[] = new Array(entryCount);
  const chunkTypes = new Uint8Array(entryCount);
  for (let i = 0; i < entryCount; i++) {
    chunkIdsHex[i] = buf.subarray(off, off + 12).toString("hex");
    chunkTypes[i] = buf[off + 11];
    off += 12;
  }

  const offsetLengths: UtocOffsetLength[] = new Array(entryCount);
  for (let i = 0; i < entryCount; i++) {
    offsetLengths[i] = {
      offset: readU40BE(buf, off),
      length: readU40BE(buf, off + 5),
    };
    off += 10;
  }

  off += (phSeedsCount + noPhCount) * 4;

  const compressionBlocks: UtocCompressionBlock[] = new Array(blockCount);
  let maxEnd = 0;
  for (let i = 0; i < blockCount; i++) {
    const bo = readU40LE(buf, off);
    const cs = readU24LE(buf, off + 5);
    const us = readU24LE(buf, off + 8);
    const cm = buf[off + 11];
    compressionBlocks[i] = { offset: bo, compressedSize: cs, uncompressedSize: us, compressionMethodIndex: cm };
    const end = bo + cs;
    if (end > maxEnd) maxEnd = end;
    off += blockEntrySize;
  }

  return {
    name,
    version,
    compressionBlockSize,
    entryCount,
    blockCount,
    chunkIdsHex,
    chunkTypes,
    offsetLengths,
    compressionBlocks,
    virtualUcasSize: alignUp(maxEnd, 16),
  };
}

export function blocksForEntry(utoc: ParsedUtoc, entryIdx: number): [number, number] {
  const ol = utoc.offsetLengths[entryIdx];
  if (!ol || ol.length === 0 || utoc.compressionBlockSize === 0) return [0, 0];
  const first = Math.floor(ol.offset / utoc.compressionBlockSize);
  const last = Math.floor((ol.offset + ol.length - 1) / utoc.compressionBlockSize);
  return [first, Math.min(last + 1, utoc.blockCount)];
}

export function mapContainerBlocksToOrig(utoc: ParsedUtoc, orig: ParsedUtoc): Float64Array {
  const origByChunkId = new Map<string, number>();
  for (let i = 0; i < orig.entryCount; i++) {
    origByChunkId.set(orig.chunkIdsHex[i], i);
  }
  const blockToOrigOffset = new Float64Array(utoc.blockCount);
  blockToOrigOffset.fill(-1);

  for (let ei = 0; ei < utoc.entryCount; ei++) {
    // Never map ContainerHeader (type 6): always served from exact local header overlay!
    if (utoc.chunkTypes[ei] === 6) continue;
    const origIdx = origByChunkId.get(utoc.chunkIdsHex[ei]);
    if (origIdx === undefined) continue;
    const [b0, b1] = blocksForEntry(utoc, ei);
    const [ob0, ob1] = blocksForEntry(orig, origIdx);
    const cnt = Math.min(b1 - b0, ob1 - ob0);
    for (let k = 0; k < cnt; k++) {
      const vb = utoc.compressionBlocks[b0 + k];
      const ob = orig.compressionBlocks[ob0 + k];
      if (vb.compressedSize === ob.compressedSize && vb.uncompressedSize === ob.uncompressedSize) {
        blockToOrigOffset[b0 + k] = ob.offset;
      }
    }
  }
  return blockToOrigOffset;
}

function readVarint(b: Uint8Array, pos: number): [number, number] {
  let lo = 0n;
  let shift = 0n;
  while (true) {
    const x = BigInt(b[pos++]);
    lo |= (x & 0x7fn) << shift;
    if ((x & 0x80n) === 0n) return [Number(lo), pos];
    shift += 7n;
  }
}

function skipField(b: Uint8Array, pos: number, wt: number): number {
  if (wt === 0) return readVarint(b, pos)[1];
  if (wt === 1) return pos + 8;
  if (wt === 2) {
    const [len, p2] = readVarint(b, pos);
    return p2 + len;
  }
  if (wt === 5) return pos + 4;
  throw new Error(`Unknown protobuf wire type ${wt}`);
}

export function parseSteamManifestUcasChunks(manifestPath: string): SteamChunk[] {
  const buf = readFileSync(manifestPath);
  const magic = buf.readUInt32LE(0);
  if (magic !== 0x71f617d0) throw new Error(`Unexpected manifest magic 0x${magic.toString(16)}`);
  const plen = buf.readUInt32LE(4);
  const p = buf.subarray(8, 8 + plen);
  const chunks: SteamChunk[] = [];
  let pos = 0;
  while (pos < p.length) {
    const [tag, p1] = readVarint(p, pos);
    if ((tag >>> 3) === 1 && (tag & 7) === 2) {
      const [len, p2] = readVarint(p, p1);
      const end = p2 + len;
      pos = end;
      let fp = p2;
      let name = "";
      while (fp < end) {
        const [ft, fp1] = readVarint(p, fp);
        const ffn = ft >>> 3;
        const fwt = ft & 7;
        if (ffn === 1 && fwt === 2) {
          const [slen, fp2] = readVarint(p, fp1);
          name = Buffer.from(p.subarray(fp2, fp2 + slen)).toString("utf8");
          fp = fp2 + slen;
        } else if (ffn === 6 && fwt === 2 && name.endsWith("pakchunk0-Windows.ucas")) {
          const [clen, fp2] = readVarint(p, fp1);
          let cp = fp2;
          const cend = fp2 + clen;
          let sha = "";
          let off = 0;
          let orig = 0;
          let comp = 0;
          while (cp < cend) {
            const [ct, cp1] = readVarint(p, cp);
            const cfn = ct >>> 3;
            const cwt = ct & 7;
            if (cfn === 1 && cwt === 2) {
              const [l, cp2] = readVarint(p, cp1);
              sha = Buffer.from(p.subarray(cp2, cp2 + l)).toString("hex");
              cp = cp2 + l;
            } else if (cfn === 3 && cwt === 0) {
              [off, cp] = readVarint(p, cp1);
            } else if (cfn === 4 && cwt === 0) {
              [orig, cp] = readVarint(p, cp1);
            } else if (cfn === 5 && cwt === 0) {
              [comp, cp] = readVarint(p, cp1);
            } else {
              cp = skipField(p, cp1, cwt);
            }
          }
          chunks.push({ sha, off, end: off + orig, orig, comp });
          fp = fp2 + clen;
        } else {
          fp = skipField(p, fp1, fwt);
        }
      }
    } else {
      pos = skipField(p, p1, tag & 7);
    }
  }
  chunks.sort((a, b) => a.off - b.off);
  return chunks;
}

type VzaFn = (inPtr: ReturnType<typeof ptr>, inLen: number, outPtr: ReturnType<typeof ptr>, outCap: number) => number | bigint;
let cachedVzaFn: VzaFn | null | undefined = undefined;

function ensureNativeVzaLinux(): VzaFn | null {
  if (cachedVzaFn !== undefined) return cachedVzaFn;
  if (process.platform !== "linux") {
    cachedVzaFn = null;
    return null;
  }
  const soPath = "/opt/ark-cloud-play/libvza_dec.so";
  if (!existsSync(soPath)) {
    const cPath = "/tmp/vza_dec.c";
    writeFileSync(cPath, VZA_DEC_C, "utf8");
    const r = Bun.spawnSync(["gcc", "-O2", "-shared", "-fPIC", cPath, "-o", soPath, "-llzma"]);
    rmSync(cPath, { force: true });
    if (r.exitCode !== 0) {
      throw new Error(`Failed to compile libvza_dec.so: ${r.stderr.toString()}`);
    }
  }
  const lib = dlopen(soPath, {
    vza_decompress_lzma_alone: {
      args: [FFIType.ptr, FFIType.u64, FFIType.ptr, FFIType.u64],
      returns: FFIType.i64,
    },
  });
  cachedVzaFn = lib.symbols.vza_decompress_lzma_alone as VzaFn;
  return cachedVzaFn;
}

function decryptAndDecompressSteamChunk(enc: Buffer, depotKey: Buffer, expectedOrigSize: number): Buffer {
  if (enc.length < 32) throw new Error(`Encrypted Steam chunk too small (${enc.length} B)`);
  const dIv = crypto.createDecipheriv("aes-256-ecb", depotKey, null);
  dIv.setAutoPadding(false);
  const iv = Buffer.concat([dIv.update(enc.subarray(0, 16)), dIv.final()]);

  const dBody = crypto.createDecipheriv("aes-256-cbc", depotKey, iv);
  const dec = Buffer.concat([dBody.update(enc.subarray(16)), dBody.final()]);

  let raw: Buffer;
  if (dec.length >= 23 && dec.subarray(0, 4).toString("ascii") === "VSZa") {
    const zstdPayload = dec.subarray(8, dec.length - 15);
    raw = Buffer.from(Bun.zstdDecompressSync(zstdPayload));
  } else if (dec.length >= 22 && dec[0] === 0x56 && dec[1] === 0x5a && dec[2] === 0x61) {
    const origSize = dec.readUInt32LE(dec.length - 6);
    const lzmaHeader = Buffer.alloc(13);
    dec.copy(lzmaHeader, 0, 7, 12);
    lzmaHeader.writeBigUInt64LE(BigInt(origSize), 5);
    const lzmaBuf = Buffer.concat([lzmaHeader, dec.subarray(12, dec.length - 10)]);
    const nativeFn = ensureNativeVzaLinux();
    if (nativeFn) {
      raw = Buffer.allocUnsafe(origSize);
      const rc = Number(nativeFn(ptr(lzmaBuf), lzmaBuf.length, ptr(raw), origSize));
      if (rc !== origSize) throw new Error(`libvza_dec.so failed (rc=${rc}, expected=${origSize})`);
    } else {
      const xz = Bun.spawnSync(["xz", "--format=lzma", "-dc"], { stdin: lzmaBuf });
      if (xz.exitCode !== 0) throw new Error(`xz lzma decode failed: ${xz.stderr.toString()}`);
      raw = Buffer.from(xz.stdout);
    }
  } else if (dec.length >= 30 && dec[0] === 0x50 && dec[1] === 0x4b && dec[2] === 0x03 && dec[3] === 0x04) {
    const method = dec.readUInt16LE(8);
    const compLen = dec.readUInt32LE(18);
    const fnameLen = dec.readUInt16LE(26);
    const extraLen = dec.readUInt16LE(28);
    const dataStart = 30 + fnameLen + extraLen;
    const dataSlice = compLen > 0 ? dec.subarray(dataStart, dataStart + compLen) : dec.subarray(dataStart);
    raw = method === 0 ? Buffer.from(dataSlice) : inflateRawSync(dataSlice);
  } else if (dec.length === expectedOrigSize) {
    raw = dec;
  } else {
    throw new Error(`Unsupported chunk magic ${dec.subarray(0, 4).toString("hex")} (dec=${dec.length})`);
  }

  if (raw.length !== expectedOrigSize) {
    throw new Error(`Decompressed size mismatch: got ${raw.length}, expected ${expectedOrigSize}`);
  }
  return raw;
}

async function fetchChunkWithRetry(sha: string, workerIdx: number): Promise<Buffer> {
  let lastErr: unknown = null;
  for (let attempt = 0; attempt < 6; attempt++) {
    const host = CDN_HOSTS[(workerIdx + attempt) % CDN_HOSTS.length];
    const url = `${host}/depot/2399831/chunk/${sha}`;
    try {
      const resp = await fetch(url, { signal: AbortSignal.timeout(25_000) });
      if (!resp.ok) throw new Error(`HTTP ${resp.status} from ${host}`);
      return Buffer.from(await resp.arrayBuffer());
    } catch (e) {
      lastErr = e;
      await Bun.sleep(Math.min(4000, 200 * (attempt + 1)));
    }
  }
  throw new Error(`Failed to fetch chunk ${sha}: ${String(lastErr)}`);
}

/** Local read-only metadata + <6 MB ContainerHeader overlay packer (never modifies Jon's Steam install). */
function cmdPackMeta(outDir: string) {
  const paksDir = "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended\\ShooterGame\\Content\\Paks";
  const origUtocPath = "C:\\Users\\Jk101\\asa-server\\client-utoc\\ShooterGame\\Content\\Paks\\pakchunk0-Windows.utoc";
  const manifestPath = "C:\\Users\\Jk101\\asa-server\\client-utoc\\.DepotDownloader\\2399831_2361110110825778296.manifest";
  const filelistPath = path.resolve(import.meta.dir, "..", "client-seed", "small-files.filelist.txt");

  mkdirSync(outDir, { recursive: true });
  for (const name of [
    "pakchunk0-Windows.utoc",
    "pakchunk98-Windows.utoc",
    "pakchunk98-Windows.ucas",
    "pakchunk98-Windows.pak",
    "pakchunk99-Windows.utoc",
    "pakchunk99-Windows.pak",
  ]) {
    copyFileSync(path.join(paksDir, name), path.join(outDir, name));
  }
  copyFileSync(manifestPath, path.join(outDir, "2399831_2361110110825778296.manifest"));
  copyFileSync(filelistPath, path.join(outDir, "small-files.filelist.txt"));

  const orig = parseUtocFile(origUtocPath);
  const pak0 = parseUtocFile(path.join(paksDir, "pakchunk0-Windows.utoc"));
  const pak99 = parseUtocFile(path.join(paksDir, "pakchunk99-Windows.utoc"));
  const map0 = mapContainerBlocksToOrig(pak0, orig);
  const map99 = mapContainerBlocksToOrig(pak99, orig);

  const chunks: Buffer[] = [];
  const entries: OverlayBlockEntry[] = [];
  let binOffset = 0;

  const extractUnmapped = (target: "pak0" | "pak99", utoc: ParsedUtoc, map: Float64Array, ucasPath: string) => {
    const fd = openSync(ucasPath, "r");
    try {
      for (let bi = 0; bi < utoc.blockCount; bi++) {
        if (map[bi] >= 0) continue;
        const blk = utoc.compressionBlocks[bi];
        const buf = Buffer.allocUnsafe(blk.compressedSize);
        const n = readSync(fd, buf, 0, blk.compressedSize, blk.offset);
        if (n !== blk.compressedSize) {
          throw new Error(`Short read on ${target} block ${bi} at ${blk.offset}`);
        }
        entries.push({
          target,
          blockIdx: bi,
          ucasOffset: blk.offset,
          compressedSize: blk.compressedSize,
          binOffset,
        });
        chunks.push(buf);
        binOffset += blk.compressedSize;
      }
    } finally {
      closeSync(fd);
    }
  };

  extractUnmapped("pak0", pak0, map0, path.join(paksDir, "pakchunk0-Windows.ucas"));
  extractUnmapped("pak99", pak99, map99, path.join(paksDir, "pakchunk99-Windows.ucas"));

  const manifest: HeaderOverlayManifest = {
    version: 1,
    pak0UcasSize: statSync(path.join(paksDir, "pakchunk0-Windows.ucas")).size,
    pak99UcasSize: statSync(path.join(paksDir, "pakchunk99-Windows.ucas")).size,
    entries,
  };
  writeFileSync(path.join(outDir, "header-overlay.json"), JSON.stringify(manifest, null, 2));
  writeFileSync(path.join(outDir, "header-overlay.bin"), Buffer.concat(chunks));

  console.log(
    JSON.stringify(
      {
        ok: true,
        outDir,
        overlayBlocks: entries.length,
        overlayBytes: binOffset,
        overlayMB: Number((binOffset / 1e6).toFixed(2)),
        pak0UcasGB: Number((manifest.pak0UcasSize / 1e9).toFixed(3)),
        pak99UcasGB: Number((manifest.pak99UcasSize / 1e9).toFixed(3)),
      },
      null,
      2,
    ),
  );
}

interface SliceWrite {
  file: 0 | 99;
  dstOff: number;
  srcOff: number;
  len: number;
}

/** Remote VM single-pass SteamPipe CDN reconstructor for pakchunk0-Windows.ucas + pakchunk99-Windows.ucas. */
async function cmdReconstruct(opts: {
  metaDir: string;
  clientDir: string;
  origUtoc: string;
  depotKeyFile: string;
  concurrency: number;
}) {
  const t0 = performance.now();
  const keyRaw = readFileSync(opts.depotKeyFile, "utf8").trim();
  // Immediately wipe key file from /dev/shm so no secret lingers on disk!
  rmSync(opts.depotKeyFile, { force: true });
  const depotKey = Buffer.from(keyRaw, "hex");
  if (depotKey.length !== 32) {
    throw new Error(`Invalid depot key length (${depotKey.length} bytes, expected 32)`);
  }

  ensureNativeVzaLinux();

  const paksDir = path.join(opts.clientDir, "ShooterGame", "Content", "Paks");
  mkdirSync(paksDir, { recursive: true });

  const overlay: HeaderOverlayManifest = JSON.parse(
    readFileSync(path.join(opts.metaDir, "header-overlay.json"), "utf8"),
  );
  const overlayBin = readFileSync(path.join(opts.metaDir, "header-overlay.bin"));

  const orig = parseUtocFile(opts.origUtoc);
  const pak0 = parseUtocFile(path.join(opts.metaDir, "pakchunk0-Windows.utoc"));
  const pak99 = parseUtocFile(path.join(opts.metaDir, "pakchunk99-Windows.utoc"));
  const map0 = mapContainerBlocksToOrig(pak0, orig);
  const map99 = mapContainerBlocksToOrig(pak99, orig);

  const steamChunks = parseSteamManifestUcasChunks(
    path.join(opts.metaDir, "2399831_2361110110825778296.manifest"),
  );
  console.log(`[reconstruct] Parsed ${steamChunks.length} Depot 2399831 SteamChunks.`);

  interface NeededBlock {
    file: 0 | 99;
    dstOff: number;
    origOff: number;
    compSize: number;
    end: number;
  }
  const blocks: NeededBlock[] = [];
  for (let bi = 0; bi < pak0.blockCount; bi++) {
    const origOff = map0[bi];
    if (origOff < 0) continue;
    const b = pak0.compressionBlocks[bi];
    blocks.push({ file: 0, dstOff: b.offset, origOff, compSize: b.compressedSize, end: origOff + b.compressedSize });
  }
  for (let bi = 0; bi < pak99.blockCount; bi++) {
    const origOff = map99[bi];
    if (origOff < 0) continue;
    const b = pak99.compressionBlocks[bi];
    blocks.push({ file: 99, dstOff: b.offset, origOff, compSize: b.compressedSize, end: origOff + b.compressedSize });
  }
  blocks.sort((a, b) => a.origOff - b.origOff);

  // Plan exact 1 MiB SteamChunks -> SliceWrites in a single sorted two-pointer pass!
  const chunkWrites = new Map<number, SliceWrite[]>();
  let si = 0;
  let totalWriteBytes = 0;
  for (const blk of blocks) {
    while (si < steamChunks.length && steamChunks[si].end <= blk.origOff) si++;
    let j = si;
    let covered = 0;
    while (j < steamChunks.length && steamChunks[j].off < blk.end) {
      const sc = steamChunks[j];
      const ovStart = Math.max(blk.origOff, sc.off);
      const ovEnd = Math.min(blk.end, sc.end);
      const len = ovEnd - ovStart;
      if (len > 0) {
        let list = chunkWrites.get(j);
        if (!list) {
          list = [];
          chunkWrites.set(j, list);
        }
        list.push({
          file: blk.file,
          dstOff: blk.dstOff + (ovStart - blk.origOff),
          srcOff: ovStart - sc.off,
          len,
        });
        covered += len;
        totalWriteBytes += len;
      }
      j++;
    }
    if (covered !== blk.compSize) {
      throw new Error(`Block origOff=${blk.origOff} (${blk.compSize} B) covered only ${covered} B`);
    }
  }

  const jobs = Array.from(chunkWrites.entries())
    .sort((a, b) => a[0] - b[0])
    .map(([idx, writes]) => ({ chunk: steamChunks[idx], writes }));

  const totalDownloadBytes = jobs.reduce((s, j) => s + j.chunk.comp, 0);
  console.log(
    `[reconstruct] Single-pass plan: ${jobs.length} Steam chunks (${(totalDownloadBytes / 1e9).toFixed(2)} GB wire -> ${(totalWriteBytes / 1e9).toFixed(2)} GB written across pak0+pak99) with ${opts.concurrency} workers`,
  );

  const pak0Path = path.join(paksDir, "pakchunk0-Windows.ucas");
  const pak99Path = path.join(paksDir, "pakchunk99-Windows.ucas");
  const fd0 = openSync(pak0Path, "w+");
  const fd99 = openSync(pak99Path, "w+");
  ftruncateSync(fd0, overlay.pak0UcasSize);
  ftruncateSync(fd99, overlay.pak99UcasSize);

  let nextIdx = 0;
  let doneChunks = 0;
  let doneWireBytes = 0;
  let doneOutBytes = 0;
  let lastLog = Date.now();
  const tDl = performance.now();

  async function worker(workerIdx: number) {
    while (true) {
      const idx = nextIdx++;
      if (idx >= jobs.length) return;
      const job = jobs[idx];
      const enc = await fetchChunkWithRetry(job.chunk.sha, workerIdx);
      const raw = decryptAndDecompressSteamChunk(enc, depotKey, job.chunk.orig);
      for (const w of job.writes) {
        const fd = w.file === 0 ? fd0 : fd99;
        let written = 0;
        while (written < w.len) {
          written += writeSync(fd, raw, w.srcOff + written, w.len - written, w.dstOff + written);
        }
        doneOutBytes += w.len;
      }
      doneWireBytes += enc.length;
      doneChunks++;
      const now = Date.now();
      if (now - lastLog >= 5000) {
        lastLog = now;
        const sec = Math.max(0.1, (performance.now() - tDl) / 1000);
        const pct = ((doneChunks / jobs.length) * 100).toFixed(1);
        const mbps = (doneWireBytes / 1e6 / sec).toFixed(1);
        const outMbps = (doneOutBytes / 1e6 / sec).toFixed(1);
        console.log(
          `  [cdn] ${pct}% (${doneChunks}/${jobs.length} chunks, ${(doneOutBytes / 1e9).toFixed(2)}/${(totalWriteBytes / 1e9).toFixed(2)} GB) | wire ${mbps} MB/s | write ${outMbps} MB/s`,
        );
      }
    }
  }

  try {
    await Promise.all(Array.from({ length: Math.min(opts.concurrency, jobs.length) }, (_, i) => worker(i)));

    // Apply exact ContainerHeader overlay blocks (<6 MB)
    for (const e of overlay.entries) {
      const fd = e.target === "pak0" ? fd0 : fd99;
      let written = 0;
      while (written < e.compressedSize) {
        written += writeSync(
          fd,
          overlayBin,
          e.binOffset + written,
          e.compressedSize - written,
          e.ucasOffset + written,
        );
      }
    }
  } finally {
    closeSync(fd0);
    closeSync(fd99);
  }

  // Install slim .utoc / .pak + pakchunk98
  for (const name of [
    "pakchunk0-Windows.utoc",
    "pakchunk98-Windows.utoc",
    "pakchunk98-Windows.ucas",
    "pakchunk98-Windows.pak",
    "pakchunk99-Windows.utoc",
    "pakchunk99-Windows.pak",
  ]) {
    copyFileSync(path.join(opts.metaDir, name), path.join(paksDir, name));
  }

  const elapsedSec = (performance.now() - t0) / 1000;
  console.log(
    JSON.stringify(
      {
        ok: true,
        elapsedSec: Number(elapsedSec.toFixed(1)),
        chunksFetched: jobs.length,
        wireGB: Number((doneWireBytes / 1e9).toFixed(3)),
        pak0Size: statSync(pak0Path).size,
        pak99Size: statSync(pak99Path).size,
        overlayApplied: overlay.entries.length,
      },
      null,
      2,
    ),
  );
}

if (import.meta.main) {
  const cmd = process.argv[2];
  const args = process.argv.slice(3);
  const getArg = (flag: string, def = "") => {
    const idx = args.indexOf(flag);
    return idx >= 0 && args[idx + 1] ? args[idx + 1] : def;
  };
  if (cmd === "pack-meta") {
    const outDir = getArg("--out-dir", path.join(import.meta.dir, ".tmp", "slim-meta"));
    cmdPackMeta(outDir);
  } else if (cmd === "reconstruct") {
    await cmdReconstruct({
      metaDir: getArg("--meta-dir", "/opt/ark-cloud-play/slim-meta"),
      clientDir: getArg("--client-dir", "/opt/asa-client"),
      origUtoc: getArg("--orig-utoc"),
      depotKeyFile: getArg("--depot-key-file", "/dev/shm/depot2399831.key"),
      concurrency: Number(getArg("--concurrency", "48")),
    });
  } else {
    console.error("Usage: bun seed-slim-client.ts <pack-meta|reconstruct> ...");
    process.exit(2);
  }
}

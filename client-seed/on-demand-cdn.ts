// on-demand-cdn.ts — Live $0-GCP Valve Steam CDN on-demand HTTP origin for UE 5.8.3 ASA IoStore streaming.
// Maps requested virtual container (.ucas) byte ranges, compression blocks, FIoChunkIds, and FIoHashes
// (for either pakchunk99-Windows or original Depot 2399831 pakchunk0-Windows) directly onto Depot 2399831
// 1 MiB Steam manifest chunks, fetches them live from Fastly/Google SteamPipe CDN with single-flight dedup,
// decrypts AES-256-CBC + decompresses VSZa/VZa in memory, and serves HTTP/1.1 206 Partial Content / 200 OK
// to client-stream's bounded persistent disk LRU cache.

import { createHash } from "node:crypto";
import { closeSync, existsSync, openSync, readFileSync, readSync, writeFileSync } from "node:fs";
import path from "node:path";
import { inflateRawSync } from "node:zlib";
import {
  decryptAndDecompressSteamChunk,
  parseSteamManifestUcasChunks,
  type SteamChunk,
} from "./fetch-native-patch";

export const DEFAULT_MANIFEST_PATH =
  "C:\\Users\\Jk101\\asa-server\\client-utoc\\.DepotDownloader\\2399831_2361110110825778296.manifest";
export const DEFAULT_ORIG_UTOC_PATH =
  "C:\\Users\\Jk101\\asa-server\\client-utoc\\ShooterGame\\Content\\Paks\\pakchunk0-Windows.utoc";
export const DEFAULT_PAK99_UTOC_PATH =
  "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended\\ShooterGame\\Content\\Paks\\pakchunk99-Windows.utoc";
const STEAM_USER_MODULE =
  "C:\\Users\\Jk101\\asa-server\\steam-tools\\node_modules\\steam-user\\index.js";

const CDN_HOSTS = [
  "https://fastly.cdn.steampipe.steamcontent.com",
  "https://google2.cdn.steampipe.steamcontent.com",
];

const TOC_MAGIC = "-==--==--==--==-";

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

export interface UtocChunkMeta {
  ioHashHex: string;
  flags: number;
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
  chunkMetas: UtocChunkMeta[];
  /** Logical virtual .ucas length (end of last 16-byte aligned block). */
  virtualUcasSize: number;
}

export interface MappedVirtualBlock {
  /** Block index in the virtual container (e.g. pakchunk99-Windows). */
  virtualBlockIdx: number;
  /** Byte offset in the virtual .ucas (e.g. pakchunk99-Windows.ucas). */
  virtualOffset: number;
  /** Exact compressed byte length of this Oodle/raw block. */
  compressedSize: number;
  /** Uncompressed byte length of this block. */
  uncompressedSize: number;
  /** Byte offset inside original Depot 2399831 pakchunk0-Windows.ucas (-1 if synthetic/unmapped). */
  origUcasOffset: number;
}

export interface ByteCopyOp {
  /** Offset into caller's output slice buffer. */
  dstOff: number;
  /** Offset into original Depot 2399831 pakchunk0-Windows.ucas. */
  origUcasOff: number;
  /** Number of bytes to copy. */
  len: number;
}

export interface SyntheticCopyOp {
  /** Offset into caller's output slice buffer. */
  dstOff: number;
  /** In-memory slice from a synthetic/local-header block (e.g. FIoContainerHeader). */
  data: Buffer;
}

export interface SteamFetchPlan {
  steamChunkIndex: number;
  chunk: SteamChunk;
  slices: Array<{
    dstOff: number;
    srcOff: number;
    len: number;
  }>;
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

/**
 * Parse a UE 5.8.3 `.utoc` v6..v8 file (read-only) into chunk IDs, offset/lengths,
 * compression block table, and BLAKE3-160 `FIoHash` chunk metas.
 */
export function parseUtocFile(utocPath: string): ParsedUtoc {
  const buf = readFileSync(utocPath);
  const name = path.basename(utocPath, path.extname(utocPath));
  return parseUtocBuffer(buf, name);
}

export function parseUtocBuffer(buf: Buffer, name: string): ParsedUtoc {
  if (buf.length < 144 || buf.subarray(0, 16).toString("ascii") !== TOC_MAGIC) {
    throw new Error(`Invalid .utoc magic in ${name}`);
  }
  const version = buf[16];
  const headerSize = buf.readUInt32LE(20);
  const entryCount = buf.readUInt32LE(24);
  const blockCount = buf.readUInt32LE(28);
  const blockEntrySize = buf.readUInt32LE(32);
  const compMethodCount = buf.readUInt32LE(36);
  const compMethodNameLen = buf.readUInt32LE(40);
  const compressionBlockSize = buf.readUInt32LE(44);
  const directoryIndexSize = buf.readUInt32LE(48);
  const containerFlags = buf[80];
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

  // Skip perfect hash tables
  off += (phSeedsCount + noPhCount) * 4;

  const compressionBlocks: UtocCompressionBlock[] = new Array(blockCount);
  let maxEnd = 0;
  for (let i = 0; i < blockCount; i++) {
    const bo = readU40LE(buf, off);
    const cs = readU24LE(buf, off + 5);
    const us = readU24LE(buf, off + 8);
    const cm = buf[off + 11];
    compressionBlocks[i] = {
      offset: bo,
      compressedSize: cs,
      uncompressedSize: us,
      compressionMethodIndex: cm,
    };
    const end = bo + cs;
    if (end > maxEnd) maxEnd = end;
    off += blockEntrySize;
  }

  // Skip compression method names
  off += compMethodCount * compMethodNameLen;

  // Skip optional signatures (flag 0x04)
  if ((containerFlags & 0x04) !== 0) {
    const hashSize = buf.readUInt32LE(off);
    off += 4 + hashSize * 2 + blockCount * 20;
  }

  // Skip DirectoryIndex
  off += directoryIndexSize;

  // ChunkMetas (UE 5.8 v8: 24 bytes = 20B FIoHash BLAKE3-160 + 1B flags + 3B pad)
  const remaining = Math.max(0, buf.length - off);
  const metaStride = entryCount > 0 ? Math.floor(remaining / entryCount) : 0;
  const chunkMetas: UtocChunkMeta[] = [];
  if (metaStride >= 21) {
    for (let i = 0; i < entryCount; i++) {
      chunkMetas.push({
        ioHashHex: buf.subarray(off, off + 20).toString("hex"),
        flags: buf[off + 20],
      });
      off += metaStride;
    }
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
    chunkMetas,
    virtualUcasSize: alignUp(maxEnd, 16),
  };
}

/** Return [firstBlock, endBlockExclusive) for a TOC entry index. */
export function blocksForEntry(utoc: ParsedUtoc, entryIdx: number): [number, number] {
  const ol = utoc.offsetLengths[entryIdx];
  if (!ol || ol.length === 0 || utoc.compressionBlockSize === 0) return [0, 0];
  const first = Math.floor(ol.offset / utoc.compressionBlockSize);
  const last = Math.floor((ol.offset + ol.length - 1) / utoc.compressionBlockSize);
  return [first, Math.min(last + 1, utoc.blockCount)];
}

export interface SyntheticHeaderSidecarEntry {
  blockIdx: number;
  offset: number;
  compressedSize: number;
  binOffset: number;
  sha256: string;
}

export interface SyntheticHeaderSidecarManifest {
  version: 1;
  container: string;
  blockCount: number;
  entries: SyntheticHeaderSidecarEntry[];
}

export function syntheticHeaderSidecarPaths(utocPath: string): { jsonPath: string; binPath: string } {
  const base = utocPath.replace(/\.utoc$/i, "");
  return {
    jsonPath: `${base}.header-blocks.json`,
    binPath: `${base}.header-blocks.bin`,
  };
}

/**
 * Extract the tiny (~700 KB) synthetic FIoContainerHeader blocks from a local `.ucas` into a
 * verified `.header-blocks.{json,bin}` sidecar so the 55 GiB `.ucas` file can be deleted safely.
 */
export function extractSyntheticHeaderSidecar(
  utocPath: string,
  origUtocPath: string,
  ucasPath: string,
): { jsonPath: string; binPath: string; blockCount: number; totalBytes: number } {
  const orig = parseUtocFile(origUtocPath);
  const utoc = parseUtocFile(utocPath);
  const idx = new VirtualContainerIndex(utoc, orig, ucasPath);
  if (idx.syntheticBackedBlocks !== idx.unmappedBlocks) {
    throw new Error(
      `Only backed ${idx.syntheticBackedBlocks}/${idx.unmappedBlocks} synthetic blocks from ${ucasPath}`,
    );
  }
  const { jsonPath, binPath } = syntheticHeaderSidecarPaths(utocPath);
  const chunks: Buffer[] = [];
  const entries: SyntheticHeaderSidecarEntry[] = [];
  let binOffset = 0;
  for (let b = 0; b < utoc.blockCount; b++) {
    const data = idx.syntheticBlocks.get(b);
    if (!data) continue;
    const blk = utoc.compressionBlocks[b];
    const sha256 = createHash("sha256").update(data).digest("hex");
    entries.push({
      blockIdx: b,
      offset: blk.offset,
      compressedSize: blk.compressedSize,
      binOffset,
      sha256,
    });
    chunks.push(data);
    binOffset += data.length;
  }
  const manifest: SyntheticHeaderSidecarManifest = {
    version: 1,
    container: utoc.name,
    blockCount: entries.length,
    entries,
  };
  writeFileSync(binPath, Buffer.concat(chunks));
  writeFileSync(jsonPath, JSON.stringify(manifest, null, 2) + "\n", "utf8");
  return { jsonPath, binPath, blockCount: entries.length, totalBytes: binOffset };
}

/**
 * ContainerTranslator maps every compression block in a virtual container (either
 * `pakchunk99-Windows` or original `pakchunk0-Windows` itself) to its exact byte offset
 * inside Depot 2399831's original `pakchunk0-Windows.ucas`.
 */
export class VirtualContainerIndex {
  readonly name: string;
  readonly utoc: ParsedUtoc;
  /** Parallel to `utoc.compressionBlocks`: original Depot 2399831 `.ucas` byte offset, or -1 if synthetic. */
  readonly blockToOrigOffset: Float64Array;
  /** Read-only in-memory cache of synthetic/unmapped blocks (e.g. ~700 KB FIoContainerHeader tail). */
  readonly syntheticBlocks = new Map<number, Buffer>();
  readonly chunkIdToEntryIdx = new Map<string, number>();
  readonly ioHashToEntryIdx = new Map<string, number>();
  readonly mappedBlocks: number;
  readonly unmappedBlocks: number;
  readonly syntheticBackedBlocks: number;

  constructor(
    utoc: ParsedUtoc,
    origUtoc: ParsedUtoc | null,
    syntheticBackingUcasPath?: string,
    syntheticHeaderSidecarJsonPath?: string,
  ) {
    this.name = utoc.name;
    this.utoc = utoc;
    this.blockToOrigOffset = new Float64Array(utoc.blockCount);
    this.blockToOrigOffset.fill(-1);

    for (let i = 0; i < utoc.entryCount; i++) {
      this.chunkIdToEntryIdx.set(utoc.chunkIdsHex[i], i);
      if (utoc.chunkMetas[i]) {
        this.ioHashToEntryIdx.set(utoc.chunkMetas[i].ioHashHex, i);
      }
    }

    let mapped = 0;
    let unmapped = 0;

    if (!origUtoc || origUtoc === utoc) {
      // Identity mapping: container IS original Depot 2399831 pakchunk0-Windows.
      for (let b = 0; b < utoc.blockCount; b++) {
        this.blockToOrigOffset[b] = utoc.compressionBlocks[b].offset;
      }
      mapped = utoc.blockCount;
    } else {
      // Build chunk_id -> entry index map for original full pakchunk0-Windows.utoc.
      const origByChunkId = new Map<string, number>();
      for (let i = 0; i < origUtoc.entryCount; i++) {
        origByChunkId.set(origUtoc.chunkIdsHex[i], i);
      }

      for (let i = 0; i < utoc.entryCount; i++) {
        const origIdx = origByChunkId.get(utoc.chunkIdsHex[i]);
        if (origIdx === undefined) continue;
        const [vStart, vEnd] = blocksForEntry(utoc, i);
        const [oStart, oEnd] = blocksForEntry(origUtoc, origIdx);
        const n = Math.min(vEnd - vStart, oEnd - oStart);
        for (let k = 0; k < n; k++) {
          const vb = utoc.compressionBlocks[vStart + k];
          const ob = origUtoc.compressionBlocks[oStart + k];
          if (vb.compressedSize === ob.compressedSize) {
            this.blockToOrigOffset[vStart + k] = ob.offset;
          }
        }
      }

      for (let b = 0; b < utoc.blockCount; b++) {
        if (this.blockToOrigOffset[b] >= 0) mapped++;
        else unmapped++;
      }
    }

    this.mappedBlocks = mapped;
    this.unmappedBlocks = unmapped;

    let backed = 0;
    if (unmapped > 0 && syntheticHeaderSidecarJsonPath && existsSync(syntheticHeaderSidecarJsonPath)) {
      const binPath = syntheticHeaderSidecarJsonPath.replace(/\.json$/i, ".bin");
      if (existsSync(binPath)) {
        const manifest = JSON.parse(
          readFileSync(syntheticHeaderSidecarJsonPath, "utf8"),
        ) as SyntheticHeaderSidecarManifest;
        const binBuf = readFileSync(binPath);
        for (const ent of manifest.entries ?? []) {
          if (ent.blockIdx < 0 || ent.blockIdx >= utoc.blockCount) continue;
          if (this.blockToOrigOffset[ent.blockIdx] >= 0) continue;
          const blk = utoc.compressionBlocks[ent.blockIdx];
          if (blk.offset !== ent.offset || blk.compressedSize !== ent.compressedSize) continue;
          const slice = Buffer.from(binBuf.subarray(ent.binOffset, ent.binOffset + ent.compressedSize));
          if (slice.length !== ent.compressedSize) continue;
          const sha = createHash("sha256").update(slice).digest("hex");
          if (sha !== ent.sha256) continue;
          this.syntheticBlocks.set(ent.blockIdx, slice);
          backed++;
        }
      }
    }
    if (backed < unmapped && syntheticBackingUcasPath && existsSync(syntheticBackingUcasPath)) {
      const fd = openSync(syntheticBackingUcasPath, "r");
      try {
        for (let b = 0; b < utoc.blockCount; b++) {
          if (this.blockToOrigOffset[b] >= 0 || this.syntheticBlocks.has(b)) continue;
          const blk = utoc.compressionBlocks[b];
          const buf = Buffer.alloc(blk.compressedSize);
          let got = 0;
          while (got < blk.compressedSize) {
            const n = readSync(fd, buf, got, blk.compressedSize - got, blk.offset + got);
            if (n <= 0) break;
            got += n;
          }
          if (got === blk.compressedSize) {
            this.syntheticBlocks.set(b, buf);
            backed++;
          }
        }
      } finally {
        closeSync(fd);
      }
    }
    this.syntheticBackedBlocks = backed;
  }

  /**
   * Plan exact byte copy operations from original Depot 2399831 `pakchunk0-Windows.ucas`
   * (plus any read-only cached synthetic FIoContainerHeader blocks) to reconstruct `[start, end]`.
   */
  planVirtualRangeWithSynthetic(start: number, end: number): {
    steamOps: ByteCopyOp[];
    syntheticOps: SyntheticCopyOp[];
  } {
    if (start < 0 || end < start || end >= this.utoc.virtualUcasSize) {
      throw new Error(
        `Range ${start}-${end} out of bounds for ${this.name} (size=${this.utoc.virtualUcasSize})`,
      );
    }

    const blocks = this.utoc.compressionBlocks;
    let lo = 0;
    let hi = blocks.length;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      const b = blocks[mid];
      if (b.offset + b.compressedSize <= start) {
        lo = mid + 1;
      } else {
        hi = mid;
      }
    }

    const steamOps: ByteCopyOp[] = [];
    const syntheticOps: SyntheticCopyOp[] = [];
    for (let i = lo; i < blocks.length; i++) {
      const b = blocks[i];
      if (b.offset > end) break;
      const ovStart = Math.max(start, b.offset);
      const ovEnd = Math.min(end + 1, b.offset + b.compressedSize);
      const len = ovEnd - ovStart;
      if (len <= 0) continue;

      const origBase = this.blockToOrigOffset[i];
      if (origBase < 0) {
        const synth = this.syntheticBlocks.get(i);
        if (!synth) {
          throw new Error(
            `Block ${i} (offset=${b.offset}) in ${this.name} is synthetic/unmapped in Depot 2399831`,
          );
        }
        const sliceOff = ovStart - b.offset;
        syntheticOps.push({
          dstOff: ovStart - start,
          data: synth.subarray(sliceOff, sliceOff + len),
        });
        continue;
      }
      steamOps.push({
        dstOff: ovStart - start,
        origUcasOff: origBase + (ovStart - b.offset),
        len,
      });
    }
    return { steamOps, syntheticOps };
  }

  /**
   * Plan exact byte copy operations from original Depot 2399831 `pakchunk0-Windows.ucas`
   * to reconstruct the requested inclusive byte range `[start, end]` of this virtual `.ucas`.
   * Inter-block 16-byte alignment padding bytes remain `0x00` in the zero-initialized output buffer.
   */
  planVirtualRange(start: number, end: number): ByteCopyOp[] {
    return this.planVirtualRangeWithSynthetic(start, end).steamOps;
  }
}

/**
 * Pure two-pointer / binary-search planner: maps arbitrary original `pakchunk0-Windows.ucas`
 * byte copy operations onto minimal overlapping Depot 2399831 1 MiB Steam CDN chunks,
 * handling straddling across 1 MiB boundaries cleanly.
 */
export function planSteamChunksForCopyOps(
  steamChunks: SteamChunk[],
  ops: ByteCopyOp[],
): SteamFetchPlan[] {
  const byIdx = new Map<number, Array<{ dstOff: number; srcOff: number; len: number }>>();

  for (const op of ops) {
    const opEnd = op.origUcasOff + op.len;
    // Binary search for first Steam chunk with chunk.end > op.origUcasOff
    let lo = 0;
    let hi = steamChunks.length;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (steamChunks[mid].end <= op.origUcasOff) {
        lo = mid + 1;
      } else {
        hi = mid;
      }
    }

    let covered = 0;
    for (let si = lo; si < steamChunks.length && steamChunks[si].off < opEnd; si++) {
      const sc = steamChunks[si];
      const ovStart = Math.max(op.origUcasOff, sc.off);
      const ovEnd = Math.min(opEnd, sc.end);
      const len = ovEnd - ovStart;
      if (len <= 0) continue;
      let list = byIdx.get(si);
      if (!list) {
        list = [];
        byIdx.set(si, list);
      }
      list.push({
        dstOff: op.dstOff + (ovStart - op.origUcasOff),
        srcOff: ovStart - sc.off,
        len,
      });
      covered += len;
    }
    if (covered !== op.len) {
      throw new Error(
        `Original .ucas range [${op.origUcasOff}, ${opEnd}) only covered ${covered}/${op.len} B by Steam manifest`,
      );
    }
  }

  return Array.from(byIdx.entries())
    .sort((a, b) => a[0] - b[0])
    .map(([steamChunkIndex, slices]) => ({
      steamChunkIndex,
      chunk: steamChunks[steamChunkIndex],
      slices,
    }));
}

/** Parse an HTTP `Range: bytes=start-end` header value. */
export function parseHttpByteRange(
  rangeHeader: string | null,
  totalSize: number,
): { start: number; end: number } | null {
  if (!rangeHeader) return null;
  const m = /^bytes=(\d+)-(\d*)$/.exec(rangeHeader.trim());
  if (!m) return null;
  const start = Number(m[1]);
  const end = m[2] ? Number(m[2]) : totalSize - 1;
  if (!Number.isFinite(start) || !Number.isFinite(end) || start < 0 || end < start || end >= totalSize) {
    return null;
  }
  return { start, end };
}

/** Bounded in-memory LRU cache for decrypted 1 MiB Steam CDN chunks (avoids re-fetching sibling blocks). */
export class SteamChunkLru {
  private readonly maxChunks: number;
  private readonly map = new Map<string, Buffer>();
  hits = 0;
  misses = 0;
  evictions = 0;

  constructor(maxChunks = 64) {
    this.maxChunks = Math.max(1, maxChunks);
  }

  get(sha: string): Buffer | undefined {
    const v = this.map.get(sha);
    if (v === undefined) {
      this.misses++;
      return undefined;
    }
    // Refresh recency
    this.map.delete(sha);
    this.map.set(sha, v);
    this.hits++;
    return v;
  }

  set(sha: string, raw: Buffer): void {
    if (this.map.has(sha)) {
      this.map.delete(sha);
    } else if (this.map.size >= this.maxChunks) {
      const oldest = this.map.keys().next().value;
      if (oldest !== undefined) {
        this.map.delete(oldest);
        this.evictions++;
      }
    }
    this.map.set(sha, raw);
  }

  get size(): number {
    return this.map.size;
  }
}

export type SteamRawChunkFetcher = (chunk: SteamChunk) => Promise<Buffer>;

export interface OnDemandOriginStats {
  requests: number;
  bytesServed: number;
  steamChunksFetched: number;
  steamEncryptedBytes: number;
  steamMicroCacheHits: number;
  steamMicroCacheMisses: number;
  singleFlightCoalesced: number;
}

/**
 * Live $0-GCP Steam CDN fetcher with single-flight deduplication and bounded 1 MiB micro-cache.
 */
export class SteamCdnOrigin {
  readonly steamChunks: SteamChunk[];
  readonly containers = new Map<string, VirtualContainerIndex>();
  readonly microCache: SteamChunkLru;
  private readonly fetcher: SteamRawChunkFetcher;
  private readonly inflight = new Map<string, Promise<Buffer>>();
  readonly stats: OnDemandOriginStats = {
    requests: 0,
    bytesServed: 0,
    steamChunksFetched: 0,
    steamEncryptedBytes: 0,
    steamMicroCacheHits: 0,
    steamMicroCacheMisses: 0,
    singleFlightCoalesced: 0,
  };

  constructor(
    steamChunks: SteamChunk[],
    containers: VirtualContainerIndex[],
    fetcher: SteamRawChunkFetcher,
    microCacheChunks = 64,
  ) {
    this.steamChunks = steamChunks;
    for (const c of containers) {
      this.containers.set(c.name, c);
    }
    this.fetcher = fetcher;
    this.microCache = new SteamChunkLru(microCacheChunks);
  }

  async getDecryptedSteamChunk(chunk: SteamChunk): Promise<Buffer> {
    const cached = this.microCache.get(chunk.sha);
    if (cached) {
      this.stats.steamMicroCacheHits++;
      return cached;
    }
    this.stats.steamMicroCacheMisses++;

    const pending = this.inflight.get(chunk.sha);
    if (pending) {
      this.stats.singleFlightCoalesced++;
      return pending;
    }

    const p = (async () => {
      try {
        const raw = await this.fetcher(chunk);
        this.stats.steamChunksFetched++;
        this.microCache.set(chunk.sha, raw);
        return raw;
      } finally {
        this.inflight.delete(chunk.sha);
      }
    })();
    this.inflight.set(chunk.sha, p);
    return p;
  }

  /** Fetch an exact inclusive byte range `[start, end]` of a registered virtual `.ucas` container. */
  async fetchVirtualRange(containerName: string, start: number, end: number): Promise<Buffer> {
    const container = this.containers.get(containerName);
    if (!container) {
      throw new Error(`Unknown container '${containerName}'`);
    }
    const len = end - start + 1;
    const { steamOps, syntheticOps } = container.planVirtualRangeWithSynthetic(start, end);
    const plan = planSteamChunksForCopyOps(this.steamChunks, steamOps);
    const out = Buffer.alloc(len); // zero-filled so 16-byte alignment padding is guaranteed 0x00

    for (const s of syntheticOps) {
      s.data.copy(out, s.dstOff);
    }

    await Promise.all(
      plan.map(async (item) => {
        const raw = await this.getDecryptedSteamChunk(item.chunk);
        for (const s of item.slices) {
          raw.copy(out, s.dstOff, s.srcOff, s.srcOff + s.len);
        }
      }),
    );

    this.stats.requests++;
    this.stats.bytesServed += len;
    return out;
  }

  /** Fetch a single raw `.ucas` compression block by container name & block index. */
  async fetchBlock(containerName: string, blockIdx: number): Promise<Buffer> {
    const container = this.containers.get(containerName);
    if (!container) {
      throw new Error(`Unknown container '${containerName}'`);
    }
    const blk = container.utoc.compressionBlocks[blockIdx];
    if (!blk) {
      throw new Error(`Block ${blockIdx} out of range for ${containerName}`);
    }
    return this.fetchVirtualRange(containerName, blk.offset, blk.offset + blk.compressedSize - 1);
  }

  /** Fetch the raw `.ucas` block-span backing a `FIoChunkId` (hex) or `FIoHash` (hex). */
  async fetchByChunkOrHash(
    containerName: string,
    idOrHashHex: string,
    subRange?: { start: number; end: number } | null,
  ): Promise<{ data: Buffer; totalSize: number; start: number; end: number }> {
    const container = this.containers.get(containerName);
    if (!container) {
      throw new Error(`Unknown container '${containerName}'`);
    }
    const key = idOrHashHex.toLowerCase();
    const entryIdx =
      container.chunkIdToEntryIdx.get(key) ?? container.ioHashToEntryIdx.get(key);
    if (entryIdx === undefined) {
      throw new Error(`Chunk/Hash ${key} not found in ${containerName}`);
    }
    const [bStart, bEnd] = blocksForEntry(container.utoc, entryIdx);
    if (bEnd <= bStart) {
      return { data: Buffer.alloc(0), totalSize: 0, start: 0, end: 0 };
    }
    const firstBlk = container.utoc.compressionBlocks[bStart];
    const lastBlk = container.utoc.compressionBlocks[bEnd - 1];
    const baseOff = firstBlk.offset;
    const totalSize = lastBlk.offset + lastBlk.compressedSize - baseOff;
    const reqStart = subRange ? subRange.start : 0;
    const reqEnd = subRange ? Math.min(subRange.end, totalSize - 1) : totalSize - 1;
    const data = await this.fetchVirtualRange(containerName, baseOff + reqStart, baseOff + reqEnd);
    return { data, totalSize, start: reqStart, end: reqEnd };
  }
}

/** Create a live Valve SteamPipe HTTPS fetcher (Fastly + Google CDN, $0 GCP). */
export function makeLiveSteamFetcher(
  depotKey: Buffer,
  depotId = 2399831,
  onEncryptedBytes?: (n: number) => void,
): SteamRawChunkFetcher {
  let hostCursor = 0;
  return async (chunk: SteamChunk): Promise<Buffer> => {
    let lastErr: unknown = null;
    const baseIdx = hostCursor++;
    for (let attempt = 0; attempt < 6; attempt++) {
      const host = CDN_HOSTS[(baseIdx + attempt) % CDN_HOSTS.length];
      const url = `${host}/depot/${depotId}/chunk/${chunk.sha}`;
      try {
        const resp = await fetch(url, { signal: AbortSignal.timeout(25_000) });
        if (!resp.ok) {
          throw new Error(`HTTP ${resp.status} from ${host}`);
        }
        const enc = Buffer.from(await resp.arrayBuffer());
        onEncryptedBytes?.(enc.length);
        return decryptAndDecompressSteamChunk(enc, depotKey, chunk.orig);
      } catch (e) {
        lastErr = e;
        await Bun.sleep(Math.min(3000, 200 * (attempt + 1)));
      }
    }
    throw new Error(`Steam CDN failed for ${chunk.sha}: ${String(lastErr)}`);
  };
}

/**
 * Start the HTTP/1.1 origin server consumed by `asa-client-stream` (and directly testable via curl/fetch).
 * Routes:
 *   GET /health
 *   GET /stats
 *   GET /ucas/<container_name>         (Range: bytes=start-end -> 206 Partial Content)
 *   GET /block/<container>/<block_idx> (200 OK raw Oodle/uncompressed block bytes)
 *   GET /chunk/<container>/<chunk_id>  (optional Range -> 200/206)
 *   GET /ias/<container>/<io_hash>.iochunk (UE 5.8 OnDemandIoStore style, optional Range)
 */
export function startOnDemandHttpServer(
  origin: SteamCdnOrigin,
  opts: { hostname?: string; port?: number } = {},
) {
  const hostname = opts.hostname ?? "127.0.0.1";
  const port = opts.port ?? 0;

  return Bun.serve({
    hostname,
    port,
    async fetch(req) {
      const url = new URL(req.url);
      const pathname = url.pathname;

      if (req.method === "GET" && pathname === "/health") {
        const containers = Array.from(origin.containers.values()).map((c) => ({
          name: c.name,
          entries: c.utoc.entryCount,
          blocks: c.utoc.blockCount,
          mappedBlocks: c.mappedBlocks,
          unmappedBlocks: c.unmappedBlocks,
          virtualUcasSize: c.utoc.virtualUcasSize,
        }));
        return Response.json({ ok: true, steamChunks: origin.steamChunks.length, containers });
      }

      if (req.method === "GET" && pathname === "/stats") {
        return Response.json({
          ...origin.stats,
          microCacheSize: origin.microCache.size,
          microCacheEvictions: origin.microCache.evictions,
        });
      }

      // GET /ucas/<container_name> with Range: bytes=start-end
      if (req.method === "GET" && pathname.startsWith("/ucas/")) {
        const cName = decodeURIComponent(pathname.slice("/ucas/".length));
        const container = origin.containers.get(cName);
        if (!container) {
          return new Response(`unknown container ${cName}`, { status: 404 });
        }
        const totalSize = container.utoc.virtualUcasSize;
        const range = parseHttpByteRange(req.headers.get("range"), totalSize);
        if (!range) {
          return new Response("Range header required (bytes=start-end)", { status: 416 });
        }
        try {
          const body = await origin.fetchVirtualRange(cName, range.start, range.end);
          return new Response(body, {
            status: 206,
            headers: {
              "Content-Type": "application/octet-stream",
              "Content-Range": `bytes ${range.start}-${range.end}/${totalSize}`,
              "Content-Length": String(body.length),
              "X-Origin": "valve-steam-cdn",
            },
          });
        } catch (e) {
          return new Response(String(e), { status: 502 });
        }
      }

      // GET /block/<container_name>/<block_idx>
      if (req.method === "GET" && pathname.startsWith("/block/")) {
        const rest = pathname.slice("/block/".length);
        const slash = rest.indexOf("/");
        if (slash <= 0) return new Response("bad block path", { status: 400 });
        const cName = decodeURIComponent(rest.slice(0, slash));
        const bIdx = Number(rest.slice(slash + 1));
        if (!Number.isInteger(bIdx) || bIdx < 0) {
          return new Response("invalid block index", { status: 400 });
        }
        try {
          const body = await origin.fetchBlock(cName, bIdx);
          return new Response(body, {
            status: 200,
            headers: {
              "Content-Type": "application/octet-stream",
              "Content-Length": String(body.length),
              "X-Origin": "valve-steam-cdn",
            },
          });
        } catch (e) {
          return new Response(String(e), { status: 404 });
        }
      }

      // GET /chunk/<container>/<chunk_id_hex> or GET /ias/<container>/<io_hash_hex>.iochunk
      if (req.method === "GET" && (pathname.startsWith("/chunk/") || pathname.startsWith("/ias/"))) {
        const isIas = pathname.startsWith("/ias/");
        const rest = pathname.slice(isIas ? "/ias/".length : "/chunk/".length);
        const slash = rest.indexOf("/");
        if (slash <= 0) return new Response("bad chunk path", { status: 400 });
        const cName = decodeURIComponent(rest.slice(0, slash));
        let key = rest.slice(slash + 1);
        if (key.endsWith(".iochunk")) key = key.slice(0, -".iochunk".length);
        const rangeHdr = req.headers.get("range");
        try {
          const container = origin.containers.get(cName);
          if (!container) return new Response(`unknown container ${cName}`, { status: 404 });
          const subRange = rangeHdr
            ? parseHttpByteRange(rangeHdr, Number.MAX_SAFE_INTEGER)
            : null;
          const res = await origin.fetchByChunkOrHash(cName, key, subRange);
          if (subRange) {
            return new Response(res.data, {
              status: 206,
              headers: {
                "Content-Type": "application/octet-stream",
                "Content-Range": `bytes ${res.start}-${res.end}/${res.totalSize}`,
                "Content-Length": String(res.data.length),
              },
            });
          }
          return new Response(res.data, {
            status: 200,
            headers: {
              "Content-Type": "application/octet-stream",
              "Content-Length": String(res.data.length),
            },
          });
        } catch (e) {
          return new Response(String(e), { status: 404 });
        }
      }

      return new Response("not found", { status: 404 });
    },
  });
}

// --- Steam CM depot key acquisition (read-only against DepotDownloader IsolatedStorage) ---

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

function findAccountConfig(): string {
  const { readdirSync } = require("node:fs") as typeof import("node:fs");
  const root = path.join(process.env.LOCALAPPDATA ?? "", "IsolatedStorage");
  const stack = [root];
  while (stack.length > 0) {
    const cur = stack.pop()!;
    if (!existsSync(cur)) continue;
    for (const ent of readdirSync(cur, { withFileTypes: true })) {
      const full = path.join(cur, ent.name);
      if (ent.isDirectory()) stack.push(full);
      else if (ent.name.toLowerCase() === "account.config") return full;
    }
  }
  throw new Error("DepotDownloader account.config not found in IsolatedStorage");
}

function readSteamRefreshToken(username: string): string {
  const dec = inflateRawSync(readFileSync(findAccountConfig()));
  let pos = 0;
  while (pos < dec.length) {
    const [tag, p1] = readVarint(dec, pos);
    const fn = tag >>> 3;
    const wt = tag & 7;
    if (wt !== 2) break;
    const [len, p2] = readVarint(dec, p1);
    if (fn === 4) {
      let mp = p2;
      const mend = p2 + len;
      let k = "";
      let v = "";
      while (mp < mend) {
        const [mt, mp1] = readVarint(dec, mp);
        const [ml, mp2] = readVarint(dec, mp1);
        const s = dec.subarray(mp2, mp2 + ml).toString("utf8");
        if ((mt >>> 3) === 1) k = s;
        else if ((mt >>> 3) === 2) v = s;
        mp = mp2 + ml;
      }
      if (k.toLowerCase() === username.toLowerCase()) return v;
    }
    pos = p2 + len;
  }
  throw new Error(`Refresh token for ${username} not found`);
}

export async function fetchDepotKeyFromSteam(
  appId = 2399830,
  depotId = 2399831,
  username = "noisemaker11",
): Promise<Buffer> {
  const mod = await import(STEAM_USER_MODULE);
  const SteamUser = mod.default ?? mod;
  const refreshToken = readSteamRefreshToken(username);
  const client = new SteamUser();
  return await new Promise<Buffer>((resolve, reject) => {
    const timer = setTimeout(() => {
      try {
        client.logOff();
      } catch {}
      reject(new Error("Timed out fetching depot key from Steam CM (30s)"));
    }, 30_000);
    client.on("loggedOn", async () => {
      try {
        const res = await client.getDepotDecryptionKey(appId, depotId);
        clearTimeout(timer);
        try {
          client.logOff();
        } catch {}
        resolve(Buffer.from(res.key));
      } catch (e) {
        clearTimeout(timer);
        try {
          client.logOff();
        } catch {}
        reject(e);
      }
    });
    client.on("error", (e: Error) => {
      clearTimeout(timer);
      reject(e);
    });
    client.logOn({ refreshToken, logonID: 781 });
  });
}

async function main() {
  const args = process.argv.slice(2);
  let port = 8089;
  let host = "127.0.0.1";
  let manifestPath = DEFAULT_MANIFEST_PATH;
  let origUtocPath = DEFAULT_ORIG_UTOC_PATH;
  let pak99UtocPath = DEFAULT_PAK99_UTOC_PATH;
  let username = "noisemaker11";
  let microCacheChunks = 64;
  let depotKeyHex = process.env.ASA_DEPOT_KEY_HEX ?? "";

  for (let i = 0; i < args.length; i++) {
    if (args[i] === "--port" && args[i + 1]) port = Number(args[++i]);
    else if (args[i] === "--host" && args[i + 1]) host = args[++i];
    else if (args[i] === "--manifest" && args[i + 1]) manifestPath = args[++i];
    else if (args[i] === "--orig-utoc" && args[i + 1]) origUtocPath = args[++i];
    else if (args[i] === "--pak99-utoc" && args[i + 1]) pak99UtocPath = args[++i];
    else if (args[i] === "--username" && args[i + 1]) username = args[++i];
    else if (args[i] === "--micro-cache" && args[i + 1]) microCacheChunks = Number(args[++i]);
    else if (args[i] === "--depot-key-hex" && args[i + 1]) depotKeyHex = args[++i];
  }

  if (args.includes("--extract-headers")) {
    const companionUcas = pak99UtocPath.replace(/\.utoc$/i, ".ucas");
    const res = extractSyntheticHeaderSidecar(pak99UtocPath, origUtocPath, companionUcas);
    console.log(JSON.stringify({ event: "headers_extracted", ...res }, null, 2));
    return;
  }

  const t0 = performance.now();
  const steamChunks = parseSteamManifestUcasChunks(manifestPath);
  const origUtoc = parseUtocFile(origUtocPath);
  const containers: VirtualContainerIndex[] = [new VirtualContainerIndex(origUtoc, null)];

  if (pak99UtocPath && existsSync(pak99UtocPath)) {
    const p99Utoc = parseUtocFile(pak99UtocPath);
    const companionUcas = pak99UtocPath.replace(/\.utoc$/i, ".ucas");
    const sidecar = syntheticHeaderSidecarPaths(pak99UtocPath);
    containers.push(
      new VirtualContainerIndex(
        p99Utoc,
        origUtoc,
        existsSync(companionUcas) ? companionUcas : undefined,
        existsSync(sidecar.jsonPath) ? sidecar.jsonPath : undefined,
      ),
    );
  }

  const depotKey = depotKeyHex
    ? Buffer.from(depotKeyHex, "hex")
    : await fetchDepotKeyFromSteam(2399830, 2399831, username);

  let originRef: SteamCdnOrigin | null = null;
  const fetcher = makeLiveSteamFetcher(depotKey, 2399831, (n) => {
    if (originRef) originRef.stats.steamEncryptedBytes += n;
  });
  originRef = new SteamCdnOrigin(steamChunks, containers, fetcher, microCacheChunks);

  const srv = startOnDemandHttpServer(originRef, { hostname: host, port });
  const initMs = (performance.now() - t0).toFixed(0);
  console.log(
    JSON.stringify({
      event: "ready",
      url: `http://${srv.hostname}:${srv.port}`,
      initMs: Number(initMs),
      steamChunks: steamChunks.length,
      containers: containers.map((c) => ({
        name: c.name,
        entries: c.utoc.entryCount,
        mappedBlocks: c.mappedBlocks,
        unmappedBlocks: c.unmappedBlocks,
        syntheticBackedBlocks: c.syntheticBackedBlocks,
        virtualUcasGiB: Number((c.utoc.virtualUcasSize / 1073741824).toFixed(3)),
      })),
    }),
  );
}

if (import.meta.main) {
  await main();
}

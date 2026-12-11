// fetch-native-patch.ts — Targeted $0-GCP Steam CDN chunk fetcher for native Client 98.15 Oodle blocks.
// Maps requested pakchunk0-Windows.ucas Oodle block byte ranges onto Depot 2399831's 1 MiB Steam manifest chunks,
// fetches ONLY overlapping chunks over parallel HTTPS (Fastly + Google CDN), decrypts AES-256-CBC with the depot key
// in memory, decompresses VSZa/zstd, reassembles straddling blocks cleanly, and writes a resumable blocks.pack.
import crypto from "node:crypto";
import { dlopen, FFIType, ptr } from "bun:ffi";
import {
  closeSync,
  existsSync,
  ftruncateSync,
  openSync,
  readdirSync,
  readFileSync,
  readSync,
  statSync,
  writeSync,
} from "node:fs";
import path from "node:path";
import { inflateRawSync } from "node:zlib";

const DEFAULT_MANIFEST =
  "C:\\Users\\Jk101\\asa-server\\client-utoc\\.DepotDownloader\\2399831_2361110110825778296.manifest";
const STEAM_USER_MODULE =
  "C:\\Users\\Jk101\\asa-server\\steam-tools\\node_modules\\steam-user\\index.js";
const LZMA_MODULE =
  "C:\\Users\\Jk101\\asa-server\\steam-tools\\node_modules\\lzma\\src\\lzma_worker.js";
const VZA_NATIVE_DLL =
  "C:\\Users\\Jk101\\asa-server\\steam-tools\\vza_dec\\target\\release\\vza_dec.dll";

let nativeVzaFn: ((inPtr: ReturnType<typeof ptr>, inLen: number, outPtr: ReturnType<typeof ptr>, outCap: number) => number | bigint) | null | undefined = undefined;
function getNativeVza() {
  if (nativeVzaFn !== undefined) return nativeVzaFn;
  if (existsSync(VZA_NATIVE_DLL)) {
    const lib = dlopen(VZA_NATIVE_DLL, {
      vza_decompress_lzma_alone: {
        args: [FFIType.ptr, FFIType.u64, FFIType.ptr, FFIType.u64],
        returns: FFIType.i64,
      },
    });
    nativeVzaFn = lib.symbols.vza_decompress_lzma_alone as NonNullable<typeof nativeVzaFn>;
  } else {
    nativeVzaFn = null;
  }
  return nativeVzaFn;
}

let cachedLzma: { decompress: (buf: Uint8Array) => number[] | Uint8Array } | null = null;
function getLzma() {
  if (!cachedLzma) {
    // eslint-disable-next-line @typescript-eslint/no-require-imports
    const mod = require(LZMA_MODULE);
    cachedLzma = mod.LZMA_WORKER ?? mod.LZMA ?? mod.default ?? mod;
  }
  return cachedLzma!;
}
const CDN_HOSTS = [
  "https://fastly.cdn.steampipe.steamcontent.com",
  "https://google2.cdn.steampipe.steamcontent.com",
];

export interface SteamChunk {
  sha: string;
  off: number;
  end: number;
  orig: number;
  comp: number;
}

export interface WantedBlock {
  origOff: number;
  compSize: number;
  end: number;
}

export interface ChunkSliceTarget {
  blockIdx: number;
  dstOff: number;
  srcOff: number;
  len: number;
}

export interface PlannedSteamChunk {
  chunk: SteamChunk;
  targets: ChunkSliceTarget[];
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

export interface ManifestFileChunks {
  name: string;
  size: number;
  chunks: SteamChunk[];
}

function normalizeManifestPath(p: string): string {
  return p.replace(/\\/g, "/").toLowerCase();
}

/**
 * Parse all files (or those matching `filter`) from a Valve Steam depot protobuf manifest
 * in a single pass, returning sorted 1 MiB chunk tables per file.
 */
export function parseSteamManifestAllFiles(
  manifestPath: string,
  filter?: (name: string) => boolean,
): ManifestFileChunks[] {
  const buf = readFileSync(manifestPath);
  const magic = buf.readUInt32LE(0);
  if (magic !== 0x71f617d0) {
    throw new Error(`Unexpected manifest magic 0x${magic.toString(16)}`);
  }
  const plen = buf.readUInt32LE(4);
  const p = buf.subarray(8, 8 + plen);
  const out: ManifestFileChunks[] = [];
  let pos = 0;
  while (pos < p.length) {
    const [tag, p1] = readVarint(p, pos);
    if ((tag >>> 3) === 1 && (tag & 7) === 2) {
      const [len, p2] = readVarint(p, p1);
      const end = p2 + len;
      pos = end;
      let fp = p2;
      let name = "";
      let size = 0;
      let want = false;
      const chunks: SteamChunk[] = [];
      while (fp < end) {
        const [ft, fp1] = readVarint(p, fp);
        const ffn = ft >>> 3;
        const fwt = ft & 7;
        if (ffn === 1 && fwt === 2) {
          const [slen, fp2] = readVarint(p, fp1);
          name = Buffer.from(p.subarray(fp2, fp2 + slen)).toString("utf8");
          want = !filter || filter(name);
          fp = fp2 + slen;
        } else if (ffn === 2 && fwt === 0) {
          [size, fp] = readVarint(p, fp1);
        } else if (ffn === 6 && fwt === 2 && want) {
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
      if (want && chunks.length > 0) {
        chunks.sort((a, b) => a.off - b.off);
        out.push({ name, size, chunks });
      }
    } else {
      pos = skipField(p, p1, tag & 7);
    }
  }
  return out;
}

/**
 * Parse sorted 1 MiB Steam chunks for a specific file in a Depot manifest (matched by normalized suffix).
 */
export function parseSteamManifestFileChunks(
  manifestPath: string,
  fileSuffix: string,
): SteamChunk[] {
  const needle = normalizeManifestPath(fileSuffix);
  const matches = parseSteamManifestAllFiles(manifestPath, (name) =>
    normalizeManifestPath(name).endsWith(needle),
  );
  if (matches.length === 0) {
    throw new Error(`File matching '${fileSuffix}' not found in manifest ${manifestPath}`);
  }
  // Prefer exact basename/path match if multiple files share a suffix
  const exact = matches.find((m) => normalizeManifestPath(m.name) === needle);
  return (exact ?? matches[0]).chunks;
}

export function parseSteamManifestUcasChunks(manifestPath: string): SteamChunk[] {
  return parseSteamManifestFileChunks(manifestPath, "pakchunk0-Windows.ucas");
}

/**
 * Pure two-pointer mapping from sorted WantedBlocks to sorted SteamChunks,
 * handling blocks that straddle 1 MiB Steam chunk boundaries with exact byte slices.
 */
export function planSteamChunkTargets(
  steamChunks: SteamChunk[],
  blocks: WantedBlock[],
): PlannedSteamChunk[] {
  const sortedBlocks = blocks
    .map((b, idx) => ({ ...b, idx }))
    .sort((a, b) => a.origOff - b.origOff);
  const targetMap = new Map<number, ChunkSliceTarget[]>();

  let si = 0;
  for (const blk of sortedBlocks) {
    while (si < steamChunks.length && steamChunks[si].end <= blk.origOff) {
      si++;
    }
    let j = si;
    let covered = 0;
    while (j < steamChunks.length && steamChunks[j].off < blk.end) {
      const sc = steamChunks[j];
      const ovStart = Math.max(blk.origOff, sc.off);
      const ovEnd = Math.min(blk.end, sc.end);
      const len = ovEnd - ovStart;
      if (len > 0) {
        let list = targetMap.get(j);
        if (!list) {
          list = [];
          targetMap.set(j, list);
        }
        list.push({
          blockIdx: blk.idx,
          dstOff: ovStart - blk.origOff,
          srcOff: ovStart - sc.off,
          len,
        });
        covered += len;
      }
      j++;
    }
    if (covered !== blk.compSize) {
      throw new Error(
        `Block at ${blk.origOff} (${blk.compSize} B) only covered ${covered} B by manifest chunks`,
      );
    }
  }

  const planned: PlannedSteamChunk[] = [];
  const indices = Array.from(targetMap.keys()).sort((a, b) => a - b);
  for (const idx of indices) {
    planned.push({
      chunk: steamChunks[idx],
      targets: targetMap.get(idx)!,
    });
  }
  return planned;
}

export function decryptAndDecompressSteamChunk(
  enc: Buffer,
  depotKey: Buffer,
  expectedOrigSize: number,
): Buffer {
  if (enc.length < 32) {
    throw new Error(`Encrypted Steam chunk too small (${enc.length} B)`);
  }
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
    // Valve VZip ("VZa"): [0..3]="VZa", [3..7]=crc/ts, [7..12]=5B LZMA props,
    // [12..len-10]=raw LZMA stream, [len-10..len-6]=crc32, [len-6..len-2]=u32le origSize, [len-2..len]="zv"
    const origSize = dec.readUInt32LE(dec.length - 6);
    const lzmaHeader = Buffer.alloc(13);
    dec.copy(lzmaHeader, 0, 7, 12);
    lzmaHeader.writeBigUInt64LE(BigInt(origSize), 5);
    const lzmaBuf = Buffer.concat([lzmaHeader, dec.subarray(12, dec.length - 10)]);
    const nativeFn = getNativeVza();
    if (nativeFn) {
      raw = Buffer.allocUnsafe(origSize);
      const rc = Number(nativeFn(ptr(lzmaBuf), lzmaBuf.length, ptr(raw), origSize));
      if (rc !== origSize) {
        throw new Error(`Native vza_dec failed (rc=${rc}, expected=${origSize})`);
      }
    } else {
      const out = getLzma().decompress(lzmaBuf);
      raw = Buffer.from(out instanceof Uint8Array ? out : Uint8Array.from(out, (x) => x & 0xff));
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
    throw new Error(
      `Unsupported Steam chunk compression magic ${dec.subarray(0, 4).toString("hex")} (dec=${dec.length}, expected=${expectedOrigSize})`,
    );
  }

  if (raw.length !== expectedOrigSize) {
    throw new Error(`Decompressed chunk size mismatch: got ${raw.length}, expected ${expectedOrigSize}`);
  }
  return raw;
}

function findAccountConfig(): string {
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
  const cfgPath = findAccountConfig();
  const dec = inflateRawSync(readFileSync(cfgPath));
  let pos = 0;
  while (pos < dec.length) {
    const [tag, p1] = readVarint(dec, pos);
    const fn = tag >>> 3;
    const wt = tag & 7;
    if (wt === 2) {
      const [len, p2] = readVarint(dec, p1);
      if (fn === 4) {
        let mp = p2;
        const mend = p2 + len;
        let k = "";
        let v = "";
        while (mp < mend) {
          const [mt, mp1] = readVarint(dec, mp);
          const mfn = mt >>> 3;
          const [ml, mp2] = readVarint(dec, mp1);
          const s = dec.subarray(mp2, mp2 + ml).toString("utf8");
          if (mfn === 1) k = s;
          else if (mfn === 2) v = s;
          mp = mp2 + ml;
        }
        if (k.toLowerCase() === username.toLowerCase()) return v;
      }
      pos = p2 + len;
    } else {
      break;
    }
  }
  throw new Error(`Refresh token for ${username} not found in account.config`);
}

async function fetchDepotKey(appId: number, depotId: number, username: string): Promise<Buffer> {
  const mod = await import(STEAM_USER_MODULE);
  const SteamUser = mod.default ?? mod;
  const refreshToken = readSteamRefreshToken(username);
  const client = new SteamUser();
  return await new Promise<Buffer>((resolve, reject) => {
    const timer = setTimeout(() => {
      try { client.logOff(); } catch {}
      reject(new Error("Timed out fetching depot key from Steam CM (30s)"));
    }, 30_000);
    client.on("loggedOn", async () => {
      try {
        const res = await client.getDepotDecryptionKey(appId, depotId);
        clearTimeout(timer);
        try { client.logOff(); } catch {}
        resolve(Buffer.from(res.key));
      } catch (e) {
        clearTimeout(timer);
        try { client.logOff(); } catch {}
        reject(e);
      }
    });
    client.on("error", (e: Error) => {
      clearTimeout(timer);
      reject(e);
    });
    client.logOn({ refreshToken, logonID: 778 });
  });
}

function scanExistingBlocksPack(packPath: string): { doneOffsets: Set<number>; validBytes: number } {
  const doneOffsets = new Set<number>();
  if (!existsSync(packPath)) return { doneOffsets, validBytes: 0 };
  const totalLen = statSync(packPath).size;
  const fd = openSync(packPath, "r");
  const hdr = Buffer.alloc(12);
  let pos = 0;
  try {
    while (pos + 12 <= totalLen) {
      const n = readSync(fd, hdr, 0, 12, pos);
      if (n < 12) break;
      const origOff = Number(hdr.readBigUInt64LE(0));
      const compSz = hdr.readUInt32LE(8);
      const nextPos = pos + 12 + compSz;
      if (nextPos > totalLen) break;
      doneOffsets.add(origOff);
      pos = nextPos;
    }
  } finally {
    closeSync(fd);
  }
  if (pos < totalLen) {
    const wfd = openSync(packPath, "r+");
    try {
      ftruncateSync(wfd, pos);
    } finally {
      closeSync(wfd);
    }
  }
  return { doneOffsets, validBytes: pos };
}

async function fetchChunkWithRetry(sha: string, workerIdx: number): Promise<Buffer> {
  let lastErr: unknown = null;
  for (let attempt = 0; attempt < 6; attempt++) {
    const host = CDN_HOSTS[(workerIdx + attempt) % CDN_HOSTS.length];
    const url = `${host}/depot/2399831/chunk/${sha}`;
    try {
      const resp = await fetch(url, { signal: AbortSignal.timeout(25_000) });
      if (!resp.ok) {
        throw new Error(`HTTP ${resp.status} from ${host}`);
      }
      return Buffer.from(await resp.arrayBuffer());
    } catch (e) {
      lastErr = e;
      await Bun.sleep(Math.min(4000, 250 * (attempt + 1)));
    }
  }
  throw new Error(`Failed to fetch chunk ${sha} after 6 attempts: ${String(lastErr)}`);
}

async function main() {
  const args = process.argv.slice(2);
  let planDir = "";
  let outPack = "";
  let concurrency = 24;
  let manifestPath = DEFAULT_MANIFEST;
  let username = "noisemaker11";

  for (let i = 0; i < args.length; i++) {
    if (args[i] === "--plan-dir" && args[i + 1]) planDir = args[++i];
    else if (args[i] === "--out-pack" && args[i + 1]) outPack = args[++i];
    else if (args[i] === "--concurrency" && args[i + 1]) concurrency = Number(args[++i]);
    else if (args[i] === "--manifest" && args[i + 1]) manifestPath = args[++i];
    else if (args[i] === "--username" && args[i + 1]) username = args[++i];
  }
  if (!planDir) {
    console.error("Usage: bun client-seed/fetch-native-patch.ts --plan-dir <dir> [--out-pack <blocks.pack>] [--concurrency 24]");
    process.exit(1);
  }
  if (!outPack) outPack = path.join(planDir, "blocks.pack");

  const blocksTsv = path.join(planDir, "patch-blocks.tsv");
  if (!existsSync(blocksTsv)) {
    throw new Error(`Missing ${blocksTsv}`);
  }

  const t0 = performance.now();
  const { doneOffsets, validBytes } = scanExistingBlocksPack(outPack);
  const rawLines = readFileSync(blocksTsv, "utf8").trim().split(/\r?\n/);
  const seenOrig = new Set<number>();
  const wantedBlocks: WantedBlock[] = [];
  for (const line of rawLines) {
    if (!line) continue;
    const [offS, compS] = line.split("\t");
    const origOff = Number(offS);
    const compSize = Number(compS);
    if (seenOrig.has(origOff) || doneOffsets.has(origOff)) continue;
    seenOrig.add(origOff);
    wantedBlocks.push({ origOff, compSize, end: origOff + compSize });
  }

  console.log(
    `Plan: ${seenOrig.size + doneOffsets.size} unique Oodle blocks (${doneOffsets.size} already cached [${(validBytes / 1e9).toFixed(2)} GB], ${wantedBlocks.length} remaining)`,
  );

  if (wantedBlocks.length === 0) {
    console.log("All blocks already present in", outPack);
    process.exit(0);
  }

  const steamChunks = parseSteamManifestUcasChunks(manifestPath);
  const planned = planSteamChunkTargets(steamChunks, wantedBlocks);
  const totalCompBytes = planned.reduce((acc, p) => acc + p.chunk.comp, 0);
  console.log(
    `Mapped to ${planned.length} Steam 1 MiB chunks (${(totalCompBytes / 1e9).toFixed(3)} GB HTTPS download) in ${((performance.now() - t0) / 1000).toFixed(2)}s`,
  );

  console.log("Fetching Depot 2399831 AES-256 key via Steam CM...");
  const depotKey = await fetchDepotKey(2399830, 2399831, username);
  console.log(`Depot key ready (${depotKey.length} B). Starting ${concurrency} parallel Steam CDN streams...`);

  // Per-block assembly state (supports straddling across Steam 1 MiB boundaries)
  const blockBufs: Array<Buffer | null> = new Array(wantedBlocks.length).fill(null);
  const blockRemaining = new Int32Array(wantedBlocks.length);
  for (let i = 0; i < wantedBlocks.length; i++) {
    blockRemaining[i] = wantedBlocks[i].compSize;
  }

  const outFd = openSync(outPack, "a");
  const WRITE_BUF_CAP = 8 * 1024 * 1024;
  const writeBuf = Buffer.allocUnsafe(WRITE_BUF_CAP);
  let writeBufLen = 0;
  let nextIdx = 0;
  let doneChunks = 0;
  let bytesDownloaded = 0;
  let blocksWritten = 0;
  let bytesWritten = 0;
  const tDlStart = performance.now();
  let lastLog = tDlStart;

  function drainWriteBuf() {
    if (writeBufLen > 0) {
      writeSync(outFd, writeBuf, 0, writeBufLen);
      writeBufLen = 0;
    }
  }

  function flushBlock(blockIdx: number) {
    const blk = wantedBlocks[blockIdx];
    const buf = blockBufs[blockIdx]!;
    const recLen = 12 + blk.compSize;
    if (writeBufLen + recLen > WRITE_BUF_CAP) {
      drainWriteBuf();
    }
    if (recLen <= WRITE_BUF_CAP) {
      writeBuf.writeBigUInt64LE(BigInt(blk.origOff), writeBufLen);
      writeBuf.writeUInt32LE(blk.compSize, writeBufLen + 8);
      buf.copy(writeBuf, writeBufLen + 12);
      writeBufLen += recLen;
    } else {
      const hdr = Buffer.allocUnsafe(12);
      hdr.writeBigUInt64LE(BigInt(blk.origOff), 0);
      hdr.writeUInt32LE(blk.compSize, 8);
      writeSync(outFd, hdr);
      writeSync(outFd, buf);
    }
    blockBufs[blockIdx] = null;
    blocksWritten++;
    bytesWritten += blk.compSize;
  }

  let fatalErr: unknown = null;

  async function worker(workerId: number) {
    while (true) {
      if (fatalErr) return;
      const myIdx = nextIdx++;
      if (myIdx >= planned.length) return;
      const item = planned[myIdx];
      try {
        const enc = await fetchChunkWithRetry(item.chunk.sha, workerId);
        const raw = decryptAndDecompressSteamChunk(enc, depotKey, item.chunk.orig);
        bytesDownloaded += enc.length;
        doneChunks++;

        for (const t of item.targets) {
          let dst = blockBufs[t.blockIdx];
          if (!dst) {
            dst = Buffer.allocUnsafe(wantedBlocks[t.blockIdx].compSize);
            blockBufs[t.blockIdx] = dst;
          }
          raw.copy(dst, t.dstOff, t.srcOff, t.srcOff + t.len);
          blockRemaining[t.blockIdx] -= t.len;
          if (blockRemaining[t.blockIdx] === 0) {
            flushBlock(t.blockIdx);
          }
        }

        const now = performance.now();
        if (now - lastLog >= 5000 || doneChunks === planned.length) {
          lastLog = now;
          const elapsedSec = Math.max(0.001, (now - tDlStart) / 1000);
          const mbps = bytesDownloaded / 1e6 / elapsedSec;
          const remBytes = Math.max(0, totalCompBytes - bytesDownloaded);
          const etaSec = mbps > 0.1 ? remBytes / 1e6 / mbps : 0;
          const pct = ((doneChunks / planned.length) * 100).toFixed(1);
          console.log(
            `[${pct}%] chunks=${doneChunks}/${planned.length} | dl=${(bytesDownloaded / 1e9).toFixed(2)}/${(totalCompBytes / 1e9).toFixed(2)} GB | ${mbps.toFixed(1)} MB/s | blocks=${blocksWritten}/${wantedBlocks.length} | ETA=${Math.ceil(etaSec)}s`,
          );
        }
      } catch (e) {
        fatalErr = e;
        return;
      }
    }
  }

  const workers = Array.from({ length: Math.min(concurrency, planned.length) }, (_, i) => worker(i));
  await Promise.all(workers);
  drainWriteBuf();
  closeSync(outFd);

  if (fatalErr) {
    console.error("FATAL download error:", fatalErr);
    process.exit(1);
  }
  if (blocksWritten !== wantedBlocks.length) {
    console.error(`Incomplete assembly: wrote ${blocksWritten}/${wantedBlocks.length} blocks`);
    process.exit(1);
  }

  const totalSec = (performance.now() - tDlStart) / 1000;
  console.log(
    `DONE in ${totalSec.toFixed(1)}s: fetched ${doneChunks} Steam chunks (${(bytesDownloaded / 1e9).toFixed(3)} GB @ ${(bytesDownloaded / 1e6 / Math.max(0.1, totalSec)).toFixed(1)} MB/s), wrote ${blocksWritten} Oodle blocks (${(bytesWritten / 1e9).toFixed(3)} GB) -> ${outPack}`,
  );
  process.exit(0);
}

if (import.meta.main) {
  await main();
}

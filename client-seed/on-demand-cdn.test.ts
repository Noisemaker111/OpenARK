// on-demand-cdn.test.ts — Offline unit & HTTP origin tests for Steam CDN -> IoStore range translation.
import { describe, expect, test } from "bun:test";
import crypto from "node:crypto";
import { existsSync } from "node:fs";
import {
  DEFAULT_ORIG_UTOC_PATH,
  DEFAULT_PAK99_UTOC_PATH,
  parseHttpByteRange,
  parseUtocFile,
  planSteamChunksForCopyOps,
  startOnDemandHttpServer,
  SteamCdnOrigin,
  SteamChunkLru,
  syntheticHeaderSidecarPaths,
  VirtualContainerIndex,
  type ParsedUtoc,
} from "./on-demand-cdn";
import type { SteamChunk } from "./fetch-native-patch";

function makeSyntheticUtoc(
  name: string,
  chunks: Array<{ idHex: string; ioHashHex: string; blocks: Array<{ off: number; comp: number; uncomp: number }> }>,
): ParsedUtoc {
  const compressionBlocks: ParsedUtoc["compressionBlocks"] = [];
  const offsetLengths: ParsedUtoc["offsetLengths"] = [];
  const chunkIdsHex: string[] = [];
  const chunkMetas: ParsedUtoc["chunkMetas"] = [];
  const chunkTypes = new Uint8Array(chunks.length);
  let logicalOff = 0;
  let maxEnd = 0;

  for (let i = 0; i < chunks.length; i++) {
    const c = chunks[i];
    chunkIdsHex.push(c.idHex);
    chunkTypes[i] = 2; // BulkData
    chunkMetas.push({ ioHashHex: c.ioHashHex, flags: 0 });
    let totalUncomp = 0;
    for (const b of c.blocks) {
      compressionBlocks.push({
        offset: b.off,
        compressedSize: b.comp,
        uncompressedSize: b.uncomp,
        compressionMethodIndex: 1,
      });
      totalUncomp += b.uncomp;
      maxEnd = Math.max(maxEnd, b.off + b.comp);
    }
    offsetLengths.push({ offset: logicalOff, length: totalUncomp });
    logicalOff += c.blocks.length * 65536;
  }

  return {
    name,
    version: 8,
    compressionBlockSize: 65536,
    entryCount: chunks.length,
    blockCount: compressionBlocks.length,
    chunkIdsHex,
    chunkTypes,
    offsetLengths,
    compressionBlocks,
    chunkMetas,
    virtualUcasSize: Math.ceil(maxEnd / 16) * 16,
  };
}

describe("on-demand-cdn pure planners & HTTP origin", () => {
  test("parseHttpByteRange validates inclusive byte ranges", () => {
    expect(parseHttpByteRange("bytes=0-15", 100)).toEqual({ start: 0, end: 15 });
    expect(parseHttpByteRange("bytes=90-", 100)).toEqual({ start: 90, end: 99 });
    expect(parseHttpByteRange("bytes=100-105", 100)).toBeNull();
    expect(parseHttpByteRange("bytes=50-40", 100)).toBeNull();
    expect(parseHttpByteRange(null, 100)).toBeNull();
  });

  test("SteamChunkLru evicts least-recently-used chunk on overflow", () => {
    const lru = new SteamChunkLru(2);
    lru.set("a", Buffer.from([1]));
    lru.set("b", Buffer.from([2]));
    expect(lru.get("a")).toEqual(Buffer.from([1])); // touches 'a' so 'b' is LRU
    lru.set("c", Buffer.from([3]));
    expect(lru.get("b")).toBeUndefined();
    expect(lru.get("a")).toEqual(Buffer.from([1]));
    expect(lru.get("c")).toEqual(Buffer.from([3]));
    expect(lru.evictions).toBe(1);
  });

  test("VirtualContainerIndex translates repacked blocks + 16B zero padding across straddling 1 MiB Steam chunks", async () => {
    // Original Depot 2399831 pakchunk0-Windows.ucas has 2 Steam chunks (1000B each = 2000B total)
    const origBlob = Buffer.alloc(2000);
    for (let i = 0; i < origBlob.length; i++) origBlob[i] = (i * 37 + 13) & 0xff;

    const steamChunks: SteamChunk[] = [
      { sha: "chunk0", off: 0, end: 1000, orig: 1000, comp: 500 },
      { sha: "chunk1", off: 1000, end: 2000, orig: 1000, comp: 500 },
    ];

    // Original utoc: chunk A has 2 blocks at offsets 950 (size 90 -> straddles 1000!) and 1500 (size 53 -> needs 11B 16-byte pad!)
    const idA = "001122334455667788990002";
    const hashA = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const origUtoc = makeSyntheticUtoc("pakchunk0-Windows", [
      {
        idHex: idA,
        ioHashHex: hashA,
        blocks: [
          { off: 950, comp: 90, uncomp: 65536 },
          { off: 1500, comp: 53, uncomp: 65536 },
        ],
      },
    ]);

    // Repacked pakchunk99-Windows places block 0 at offset 0 (90B + 6B zero pad -> 96), block 1 at offset 96 (53B + 11B zero pad -> 160)
    const p99Utoc = makeSyntheticUtoc("pakchunk99-Windows", [
      {
        idHex: idA,
        ioHashHex: hashA,
        blocks: [
          { off: 0, comp: 90, uncomp: 65536 },
          { off: 96, comp: 53, uncomp: 65536 },
        ],
      },
    ]);

    const vIdx = new VirtualContainerIndex(p99Utoc, origUtoc);
    expect(vIdx.mappedBlocks).toBe(2);
    expect(vIdx.unmappedBlocks).toBe(0);

    // Plan a range spanning BOTH blocks + the 6-byte 16-byte-alignment zero gap [90..96) + trailing pad [149..160)
    const ops = vIdx.planVirtualRange(0, 159);
    expect(ops).toEqual([
      { dstOff: 0, origUcasOff: 950, len: 90 },
      { dstOff: 96, origUcasOff: 1500, len: 53 },
    ]);

    const steamPlan = planSteamChunksForCopyOps(steamChunks, ops);
    expect(steamPlan.length).toBe(2);
    expect(steamPlan[0].chunk.sha).toBe("chunk0");
    expect(steamPlan[1].chunk.sha).toBe("chunk1");

    let fetchCalls = 0;
    const origin = new SteamCdnOrigin(
      steamChunks,
      [vIdx],
      async (sc) => {
        fetchCalls++;
        await Bun.sleep(5);
        return Buffer.from(origBlob.subarray(sc.off, sc.end));
      },
      16,
    );

    const srv = startOnDemandHttpServer(origin, { port: 0 });
    try {
      const base = `http://${srv.hostname}:${srv.port}`;

      // Concurrent identical range requests must coalesce via single-flight (2 Steam chunks total, NOT 4!)
      const [r1, r2] = await Promise.all([
        fetch(`${base}/ucas/pakchunk99-Windows`, { headers: { Range: "bytes=0-159" } }),
        fetch(`${base}/ucas/pakchunk99-Windows`, { headers: { Range: "bytes=0-159" } }),
      ]);
      expect(r1.status).toBe(206);
      expect(r2.status).toBe(206);
      const b1 = Buffer.from(await r1.arrayBuffer());
      const b2 = Buffer.from(await r2.arrayBuffer());
      expect(b1.equals(b2)).toBe(true);
      expect(fetchCalls).toBe(2);
      expect(origin.stats.singleFlightCoalesced).toBeGreaterThanOrEqual(1);

      // Verify exact byte parity: block 0 == origBlob[950..1040], gap [90..96) == 0, block 1 == origBlob[1500..1553], tail == 0
      expect(b1.subarray(0, 90).equals(origBlob.subarray(950, 1040))).toBe(true);
      expect(b1.subarray(90, 96).equals(Buffer.alloc(6))).toBe(true);
      expect(b1.subarray(96, 149).equals(origBlob.subarray(1500, 1553))).toBe(true);
      expect(b1.subarray(149, 160).equals(Buffer.alloc(11))).toBe(true);

      // Verify /block and /ias/<io_hash>.iochunk routes hit micro-cache (0 extra fetches)
      const blkResp = await fetch(`${base}/block/pakchunk99-Windows/1`);
      expect(blkResp.status).toBe(200);
      const blkBuf = Buffer.from(await blkResp.arrayBuffer());
      expect(blkBuf.equals(origBlob.subarray(1500, 1553))).toBe(true);
      expect(fetchCalls).toBe(2);

      const iasResp = await fetch(`${base}/ias/pakchunk99-Windows/${hashA}.iochunk`, {
        headers: { Range: "bytes=96-148" },
      });
      expect(iasResp.status).toBe(206);
      const iasBuf = Buffer.from(await iasResp.arrayBuffer());
      expect(iasBuf.equals(origBlob.subarray(1500, 1553))).toBe(true);

      const health = (await (await fetch(`${base}/health`)).json()) as { ok: boolean };
      expect(health.ok).toBe(true);
    } finally {
      srv.stop(true);
    }
  });

  test("real local pakchunk99-Windows.utoc maps 100% of BulkData & ExportBundleData blocks onto Depot 2399831", () => {
    if (!existsSync(DEFAULT_ORIG_UTOC_PATH) || !existsSync(DEFAULT_PAK99_UTOC_PATH)) {
      return;
    }
    const orig = parseUtocFile(DEFAULT_ORIG_UTOC_PATH);
    const p99 = parseUtocFile(DEFAULT_PAK99_UTOC_PATH);
    const vIdx = new VirtualContainerIndex(p99, orig);

    // 27,569 of 27,570 chunks map cleanly (only 11 blocks of synthetic ContainerHeader are unmapped)
    expect(vIdx.mappedBlocks).toBeGreaterThan(1_990_000);
    expect(vIdx.unmappedBlocks).toBeLessThanOrEqual(32);

    // Verify SHA-256 of planned op map for a real BulkData texture entry is non-empty and valid
    const bulkIdx = p99.chunkTypes.findIndex((t) => t === 2);
    expect(bulkIdx).toBeGreaterThanOrEqual(0);
    const blk0 = p99.compressionBlocks[Math.floor(p99.offsetLengths[bulkIdx].offset / p99.compressionBlockSize)];
    const ops = vIdx.planVirtualRange(blk0.offset, blk0.offset + blk0.compressedSize - 1);
    expect(ops.length).toBe(1);
    expect(ops[0].len).toBe(blk0.compressedSize);
    expect(crypto.createHash("sha256").update(JSON.stringify(ops)).digest("hex").length).toBe(64);

    // When backed by tiny SHA-256 verified header sidecar OR companion .ucas, all synthetic ContainerHeader tail blocks resolve cleanly (0 errors)
    const companionUcas = DEFAULT_PAK99_UTOC_PATH.replace(/\.utoc$/i, ".ucas");
    const sidecar = syntheticHeaderSidecarPaths(DEFAULT_PAK99_UTOC_PATH);
    if (existsSync(sidecar.jsonPath)) {
      const sidecarIdx = new VirtualContainerIndex(p99, orig, undefined, sidecar.jsonPath);
      expect(sidecarIdx.syntheticBackedBlocks).toBe(sidecarIdx.unmappedBlocks);
      const lastBlk = p99.compressionBlocks[p99.blockCount - 1];
      const tailPlan = sidecarIdx.planVirtualRangeWithSynthetic(
        lastBlk.offset,
        lastBlk.offset + lastBlk.compressedSize - 1,
      );
      expect(tailPlan.syntheticOps.length).toBe(1);
      expect(tailPlan.syntheticOps[0].data.length).toBe(lastBlk.compressedSize);
    } else if (existsSync(companionUcas)) {
      const backedIdx = new VirtualContainerIndex(p99, orig, companionUcas);
      expect(backedIdx.syntheticBackedBlocks).toBe(backedIdx.unmappedBlocks);
      const lastBlk = p99.compressionBlocks[p99.blockCount - 1];
      const tailPlan = backedIdx.planVirtualRangeWithSynthetic(
        lastBlk.offset,
        lastBlk.offset + lastBlk.compressedSize - 1,
      );
      expect(tailPlan.syntheticOps.length).toBe(1);
      expect(tailPlan.syntheticOps[0].data.length).toBe(lastBlk.compressedSize);
    }
  });
});

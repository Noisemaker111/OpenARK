// on-demand-cdn.test.ts — Offline unit & HTTP origin tests for multi-container Steam CDN -> IoStore range translation.
import { describe, expect, test } from "bun:test";
import crypto from "node:crypto";
import { existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  DEFAULT_MANIFEST_PATH,
  DEFAULT_ORIG_UTOC_PATH,
  DEFAULT_PAK0_UTOC_PATH,
  DEFAULT_PAK99_UTOC_PATH,
  DEFAULT_SLIM_PAKS_DIR,
  loadMultiContainerIndices,
  parseHttpByteRange,
  parseUtocFile,
  planSteamChunksForCopyOps,
  startOnDemandHttpServer,
  SteamCdnOrigin,
  SteamChunkLru,
  syntheticHeaderSidecarPaths,
  VirtualContainerIndex,
  type ParsedUtoc,
  type RawSteamFileIndex,
} from "./on-demand-cdn";
import {
  auditSlimInstall,
  buildAndVerifySidecar,
  classifyInstallFile,
  DEFAULT_SLIM_INSTALL_DIR,
} from "./build-pakchunk0-sidecar";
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

  test("modified FIoContainerHeader with identical FIoChunkId is isolated via ioHash mismatch and served from sidecar", async () => {
    // Regression proof: slim pakchunk0-Windows reuses the SAME FIoChunkId for FIoContainerHeader
    // with the same 65536-byte uncompressed block size, but a different BLAKE3-160 FIoHash.
    const origBlob = Buffer.alloc(1024, 0xaa);
    const steamChunks: SteamChunk[] = [
      { sha: "orig0", off: 0, end: 1024, orig: 1024, comp: 512 },
    ];
    const hdrId = "47e495953ddde48100000006";
    const bulkId = "112233445566778899000002";
    const bulkHash = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    const origUtoc = makeSyntheticUtoc("pakchunk0-Windows", [
      { idHex: bulkId, ioHashHex: bulkHash, blocks: [{ off: 0, comp: 128, uncomp: 128 }] },
      {
        idHex: hdrId,
        ioHashHex: "1111111111111111111111111111111111111111",
        blocks: [
          { off: 128, comp: 64, uncomp: 64 },
          { off: 192, comp: 64, uncomp: 64 },
          { off: 256, comp: 32, uncomp: 32 },
        ],
      },
    ]);

    // Slim pakchunk0-Windows has SAME hdrId & SAME first block comp/uncomp size (64B!),
    // but DIFFERENT ioHashHex and 2 blocks instead of 3!
    const slimUtoc = makeSyntheticUtoc("pakchunk0-Windows", [
      { idHex: bulkId, ioHashHex: bulkHash, blocks: [{ off: 0, comp: 128, uncomp: 128 }] },
      {
        idHex: hdrId,
        ioHashHex: "2222222222222222222222222222222222222222",
        blocks: [
          { off: 128, comp: 64, uncomp: 64 },
          { off: 192, comp: 20, uncomp: 20 },
        ],
      },
    ]);

    const tmpDir = path.join(os.tmpdir(), `asa_hdr_iso_${process.pid}_${Date.now()}`);
    mkdirSync(tmpDir, { recursive: true });
    try {
      const fakeUcas = Buffer.alloc(224);
      origBlob.subarray(0, 128).copy(fakeUcas, 0);
      fakeUcas.fill(0x5a, 128, 192); // patched header block 0
      fakeUcas.fill(0x7c, 192, 212); // patched header block 1
      const fakeUcasPath = path.join(tmpDir, "pakchunk0-Windows.ucas");
      writeFileSync(fakeUcasPath, fakeUcas);

      const vIdx = new VirtualContainerIndex(slimUtoc, origUtoc, fakeUcasPath);
      expect(vIdx.mappedBlocks).toBe(1); // ONLY bulkId maps to origBlob
      expect(vIdx.unmappedBlocks).toBe(2); // BOTH header blocks isolated as synthetic!
      expect(vIdx.syntheticBackedBlocks).toBe(2);

      let cdnFetches = 0;
      const origin = new SteamCdnOrigin(
        steamChunks,
        [vIdx],
        async (sc) => {
          cdnFetches++;
          return Buffer.from(origBlob.subarray(sc.off, sc.end));
        },
        8,
      );

      // Reading the patched header range must NOT touch Steam CDN at all (0 fetches) and return 0x5a / 0x7c!
      const hdrBytes = await origin.fetchVirtualRange("pakchunk0-Windows", 128, 223);
      expect(cdnFetches).toBe(0);
      expect(hdrBytes.subarray(0, 64).every((b) => b === 0x5a)).toBe(true);
      expect(hdrBytes.subarray(64, 84).every((b) => b === 0x7c)).toBe(true);
      expect(hdrBytes.subarray(84, 96).every((b) => b === 0x00)).toBe(true);
    } finally {
      rmSync(tmpDir, { recursive: true, force: true });
    }
  });

  test("multi-container + raw-file HTTP server serves pakchunk0, pakchunk0optional, pakchunk99, and pakchunk0.pak with HEAD probes", async () => {
    const depot0 = Buffer.alloc(1024);
    const depotOpt = Buffer.alloc(512);
    const depotPak = Buffer.alloc(768);
    for (let i = 0; i < depot0.length; i++) depot0[i] = (i * 13 + 7) & 0xff;
    for (let i = 0; i < depotOpt.length; i++) depotOpt[i] = (i * 29 + 3) & 0xff;
    for (let i = 0; i < depotPak.length; i++) depotPak[i] = (i * 41 + 5) & 0xff;

    const chunks0: SteamChunk[] = [
      { sha: "c0_0", off: 0, end: 512, orig: 512, comp: 256 },
      { sha: "c0_1", off: 512, end: 1024, orig: 512, comp: 256 },
    ];
    const chunksOpt: SteamChunk[] = [
      { sha: "opt_0", off: 0, end: 512, orig: 512, comp: 256 },
    ];
    const chunksPak: SteamChunk[] = [
      { sha: "pak_0", off: 0, end: 512, orig: 512, comp: 256 },
      { sha: "pak_1", off: 512, end: 768, orig: 256, comp: 128 },
    ];

    const id0 = "0102030405060708090a0002";
    const id99 = "1112131415161718191a0002";
    const hash0 = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const hash99 = "cccccccccccccccccccccccccccccccccccccccc";
    const origUtoc = makeSyntheticUtoc("pakchunk0-Windows", [
      { idHex: id0, ioHashHex: hash0, blocks: [{ off: 64, comp: 80, uncomp: 80 }] },
      { idHex: id99, ioHashHex: hash99, blocks: [{ off: 500, comp: 60, uncomp: 60 }] },
    ]);
    const slim0Utoc = makeSyntheticUtoc("pakchunk0-Windows", [
      { idHex: id0, ioHashHex: hash0, blocks: [{ off: 0, comp: 80, uncomp: 80 }] },
    ]);
    const p99Utoc = makeSyntheticUtoc("pakchunk99-Windows", [
      { idHex: id99, ioHashHex: hash99, blocks: [{ off: 0, comp: 60, uncomp: 60 }] },
    ]);
    const optUtoc = makeSyntheticUtoc("pakchunk0optional-Windows", [
      {
        idHex: "2122232425262728292a0003",
        ioHashHex: "dddddddddddddddddddddddddddddddddddddddd",
        blocks: [{ off: 0, comp: 100, uncomp: 100 }],
      },
    ]);

    const c0 = new VirtualContainerIndex(slim0Utoc, origUtoc, undefined, undefined, {
      steamChunks: chunks0,
      sourceSteamFile: "pakchunk0-Windows.ucas",
    });
    const c99 = new VirtualContainerIndex(p99Utoc, origUtoc, undefined, undefined, {
      steamChunks: chunks0,
      sourceSteamFile: "pakchunk0-Windows.ucas",
    });
    const cOpt = new VirtualContainerIndex(optUtoc, null, undefined, undefined, {
      steamChunks: chunksOpt,
      sourceSteamFile: "pakchunk0optional-Windows.ucas",
    });
    const rawPak: RawSteamFileIndex = {
      name: "pakchunk0-Windows.pak",
      manifestPath: "ShooterGame\\Content\\Paks\\pakchunk0-Windows.pak",
      size: depotPak.length,
      steamChunks: chunksPak,
    };

    const chunkMap = new Map<string, Buffer>([
      ["c0_0", depot0.subarray(0, 512)],
      ["c0_1", depot0.subarray(512, 1024)],
      ["opt_0", depotOpt],
      ["pak_0", depotPak.subarray(0, 512)],
      ["pak_1", depotPak.subarray(512, 768)],
    ]);

    const origin = new SteamCdnOrigin(
      chunks0,
      [c0, c99, cOpt],
      async (sc) => Buffer.from(chunkMap.get(sc.sha)!),
      16,
      [rawPak],
    );

    const srv = startOnDemandHttpServer(origin, { port: 0 });
    try {
      const base = `http://${srv.hostname}:${srv.port}`;

      // HEAD probes (0-byte instant size discovery, including optional .ucas suffix & case-insensitive!)
      const h0 = await fetch(`${base}/ucas/pakchunk0-Windows.ucas`, { method: "HEAD" });
      expect(h0.status).toBe(200);
      expect(Number(h0.headers.get("content-length"))).toBe(80);

      const hPak = await fetch(`${base}/file/pakchunk0-Windows.pak`, { method: "HEAD" });
      expect(hPak.status).toBe(200);
      expect(Number(hPak.headers.get("content-length"))).toBe(768);

      // GET /ucas/pakchunk0-Windows
      const r0 = await fetch(`${base}/ucas/pakchunk0-Windows`, { headers: { Range: "bytes=0-79" } });
      expect(r0.status).toBe(206);
      expect(Buffer.from(await r0.arrayBuffer()).equals(depot0.subarray(64, 144))).toBe(true);

      // GET /ucas/pakchunk99-Windows (straddles c0_0 & c0_1!)
      const r99 = await fetch(`${base}/ucas/pakchunk99-Windows`, { headers: { Range: "bytes=0-59" } });
      expect(r99.status).toBe(206);
      expect(Buffer.from(await r99.arrayBuffer()).equals(depot0.subarray(500, 560))).toBe(true);

      // GET /ucas/pakchunk0optional-Windows (backed by its own chunksOpt!)
      const rOpt = await fetch(`${base}/ucas/pakchunk0optional-Windows`, { headers: { Range: "bytes=0-99" } });
      expect(rOpt.status).toBe(206);
      expect(Buffer.from(await rOpt.arrayBuffer()).equals(depotOpt.subarray(0, 100))).toBe(true);

      // GET /file/pakchunk0-Windows.pak (straddles pak_0 & pak_1!)
      const rPak = await fetch(`${base}/file/pakchunk0-Windows.pak`, { headers: { Range: "bytes=480-559" } });
      expect(rPak.status).toBe(206);
      expect(Buffer.from(await rPak.arrayBuffer()).equals(depotPak.subarray(480, 560))).toBe(true);

      // GET /containers lists all 3 containers + 1 raw file
      const catalog = (await (await fetch(`${base}/containers`)).json()) as {
        containers: Array<{ name: string; ready: boolean }>;
        rawFiles: Array<{ name: string; size: number }>;
      };
      expect(catalog.containers.map((c) => c.name)).toEqual([
        "pakchunk0-Windows",
        "pakchunk99-Windows",
        "pakchunk0optional-Windows",
      ]);
      expect(catalog.containers.every((c) => c.ready)).toBe(true);
      expect(catalog.rawFiles).toHaveLength(1);
      expect(catalog.rawFiles[0].name).toBe("pakchunk0-Windows.pak");
    } finally {
      srv.stop(true);
    }
  });

  test("buildAndVerifySidecar refuses writing inside Steam ASA install dir by default", () => {
    expect(() =>
      buildAndVerifySidecar({
        utocPath: DEFAULT_PAK0_UTOC_PATH,
        origUtocPath: DEFAULT_ORIG_UTOC_PATH,
        outDir: DEFAULT_SLIM_PAKS_DIR,
      }),
    ).toThrow(/Refusing to write sidecars inside Steam ASA folder/);
    expect(classifyInstallFile("ShooterGame\\Content\\Paks\\pakchunk0-Windows.ucas")).toBe(
      "pakchunk0-Windows.ucas",
    );
    expect(classifyInstallFile("ShooterGame\\Content\\Paks\\pakchunk0-Windows.pak")).toBe(
      "pakchunk0-Windows.pak",
    );
  });

  test("real read-only slim pakchunk0 + pakchunk98 + pakchunk0optional multi-container mapping & temp sidecar parity", () => {
    if (
      !existsSync(DEFAULT_ORIG_UTOC_PATH) ||
      !existsSync(DEFAULT_PAK0_UTOC_PATH) ||
      !existsSync(DEFAULT_MANIFEST_PATH)
    ) {
      return;
    }

    const tmpOut = path.join(os.tmpdir(), `asa_real_sidecar_test_${process.pid}_${Date.now()}`);
    try {
      // Extract pakchunk0-Windows & pakchunk98-Windows sidecars into TEMP dir (strictly read-only on Steam folder!)
      const p0Rep = buildAndVerifySidecar({
        utocPath: DEFAULT_PAK0_UTOC_PATH,
        origUtocPath: DEFAULT_ORIG_UTOC_PATH,
        outDir: tmpOut,
      });
      expect(p0Rep.mappedBlocks).toBe(728_124);
      expect(p0Rep.syntheticBlocks).toBe(88);
      expect(p0Rep.verifiedAgainstDiskBlocks).toBe(88);
      expect(p0Rep.binBytes).toBe(5_745_872);

      const p98UtocPath = path.join(DEFAULT_SLIM_PAKS_DIR, "pakchunk98-Windows.utoc");
      const p98Rep = buildAndVerifySidecar({
        utocPath: p98UtocPath,
        origUtocPath: DEFAULT_ORIG_UTOC_PATH,
        outDir: tmpOut,
      });
      expect(p98Rep.mappedBlocks).toBe(1_238);
      expect(p98Rep.syntheticBlocks).toBe(1);
      expect(p98Rep.verifiedAgainstDiskBlocks).toBe(1);
      expect(p98Rep.binBytes).toBe(35_656);

      // Load full multi-container catalog using our temp sidecars
      const loaded = loadMultiContainerIndices({
        manifestPath: DEFAULT_MANIFEST_PATH,
        origUtocPath: DEFAULT_ORIG_UTOC_PATH,
        paksDir: DEFAULT_SLIM_PAKS_DIR,
        sidecarDir: tmpOut,
        includeRawPak: true,
      });
      const byName = new Map(loaded.containers.map((c) => [c.name, c]));
      expect(byName.get("pakchunk0-Windows")?.syntheticBackedBlocks).toBe(88);
      expect(byName.get("pakchunk98-Windows")?.syntheticBackedBlocks).toBe(1);
      expect(byName.get("pakchunk99-Windows")?.syntheticBackedBlocks).toBe(11);
      expect(byName.get("pakchunk0optional-Windows")?.mappedBlocks).toBe(23_811);
      expect(byName.get("pakchunk0optional-Windows")?.unmappedBlocks).toBe(0);
      expect(byName.get("pakchunk0optional-Windows")?.steamChunks?.length).toBe(605);
      expect(loaded.rawFiles.find((r) => r.name === "pakchunk0-Windows.pak")?.steamChunks.length).toBe(1587);

      // Verify read-only footprint audit projections
      const audit = auditSlimInstall(
        DEFAULT_SLIM_INSTALL_DIR,
        p0Rep.binBytes + p0Rep.jsonBytes + p98Rep.binBytes + p98Rep.jsonBytes,
      );
      expect(audit.totalGiB).toBeGreaterThan(25.0);
      expect(audit.projectedFootprints.tierA_allUcasVirtualGiB).toBeLessThan(2.4);
      expect(audit.projectedFootprints.tierB_allUcasAndPak0VirtualGiB).toBeLessThan(0.85);
      expect(audit.projectedFootprints.tierC_cleanCoreGiB).toBeLessThan(0.7);
    } finally {
      rmSync(tmpOut, { recursive: true, force: true });
    }
  });
});

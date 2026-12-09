// seed.test.ts — Offline unit tests for ASA client-seed manifest filtering, Steam CDN chunk planning/decryption, and Steam appmanifest_2399830.acf generation.
import { describe, expect, test } from "bun:test";
import crypto from "node:crypto";
import { filterSmallClientFiles, parseDepotManifest } from "./download-small";
import {
  decryptAndDecompressSteamChunk,
  planSteamChunkTargets,
  type SteamChunk,
  type WantedBlock,
} from "./fetch-native-patch";
import { buildAppManifestAcf } from "./steam-manifest";

const SAMPLE_MANIFEST = `
Content Manifest for Depot 2399831

          Size Chunks File SHA                                 Flags Name
             0      0 0000000000000000000000000000000000000000    40 ShooterGame
     245095528    235 2748c5307935553d126c19de0ea517203828a183     0 ShooterGame\\Binaries\\Win64\\ArkAscended.exe
     733183848    700 2717ba06362efc6d63eaf216dd43cec0b1a45a87     0 ShooterGame\\Content\\Movies\\TheIsland_in.bk2
  203126520400 202950 c62c9a7c4f3b6b399eef256f9e20841bdd6ed5ab     0 ShooterGame\\Content\\Paks\\pakchunk0-Windows.ucas
      94069845     90 e9490d3fadf4d8c3a0860737e4f76264827793f6     0 ShooterGame\\Content\\Paks\\pakchunk0-Windows.utoc
    1619996098   1587 04fbd8426f6ab1470866d15821aae18e3b119ad8     0 ShooterGame\\Content\\Paks\\pakchunk0-Windows.pak
`;

describe("client-seed offline invariants", () => {
  test("filterSmallClientFiles skips dirs, movies, and pakchunk0-Windows.ucas", () => {
    const entries = parseDepotManifest(SAMPLE_MANIFEST);
    expect(entries.length).toBe(6);
    const res = filterSmallClientFiles(entries);
    expect(res.kept.map((e) => e.name)).toEqual([
      "ShooterGame/Binaries/Win64/ArkAscended.exe",
      "ShooterGame/Content/Paks/pakchunk0-Windows.utoc",
      "ShooterGame/Content/Paks/pakchunk0-Windows.pak",
    ]);
    expect(res.skippedMovies).toBe(1);
    expect(res.skippedUcasBytes).toBe(203126520400);
  });

  test("buildAppManifestAcf writes required Steam fields with AutoUpdateBehavior=1", () => {
    const acf = buildAppManifestAcf({ sizeOnDiskBytes: 27_400_000_000, lastUpdatedUnix: 1796800000 });
    expect(acf).toContain('"appid"\t\t"2399830"');
    expect(acf).toContain('"StateFlags"\t\t"4"');
    expect(acf).toContain('"buildid"\t\t"26821536"');
    expect(acf).toContain('"AutoUpdateBehavior"\t\t"1"');
    expect(acf).toContain('"manifest"\t\t"2361110110825778296"');
    expect(acf).toContain('"SizeOnDisk"\t\t"27400000000"');
  });

  test("planSteamChunkTargets splits straddling Oodle blocks accurately across 1 MiB Steam chunks", () => {
    const steamChunks: SteamChunk[] = [
      { sha: "aa", off: 0, end: 1000, orig: 1000, comp: 500 },
      { sha: "bb", off: 1000, end: 2000, orig: 1000, comp: 500 },
      { sha: "cc", off: 2000, end: 3000, orig: 1000, comp: 500 },
    ];
    const blocks: WantedBlock[] = [
      { origOff: 900, compSize: 250, end: 1150 }, // straddles chunk 0 & 1
      { origOff: 2100, compSize: 100, end: 2200 }, // inside chunk 2
    ];
    const planned = planSteamChunkTargets(steamChunks, blocks);
    expect(planned.length).toBe(3);
    // Simulate reassembly from raw Steam chunk payloads
    const rawPayloads = [
      Buffer.alloc(1000, 0x11),
      Buffer.alloc(1000, 0x22),
      Buffer.alloc(1000, 0x33),
    ];
    const out = blocks.map((b) => Buffer.alloc(b.compSize));
    planned.forEach((p, idx) => {
      for (const t of p.targets) {
        rawPayloads[idx].copy(out[t.blockIdx], t.dstOff, t.srcOff, t.srcOff + t.len);
      }
    });
    expect(out[0].subarray(0, 100).every((x) => x === 0x11)).toBe(true);
    expect(out[0].subarray(100, 250).every((x) => x === 0x22)).toBe(true);
    expect(out[1].every((x) => x === 0x33)).toBe(true);
  });

  test("decryptAndDecompressSteamChunk round-trips AES-256-ECB+CBC + VSZa zstd", () => {
    const key = crypto.randomBytes(32);
    const iv = crypto.randomBytes(16);
    const plain = Buffer.alloc(4096);
    for (let i = 0; i < plain.length; i++) plain[i] = (i * 37) & 0xff;
    const zstd = Buffer.from(Bun.zstdCompressSync(plain));
    const vsza = Buffer.concat([
      Buffer.from("VSZa", "ascii"),
      Buffer.alloc(4), // header crc placeholder
      zstd,
      Buffer.alloc(12), // footer crc/size/flags
      Buffer.from("zsv", "ascii"),
    ]);
    const eIv = crypto.createCipheriv("aes-256-ecb", key, null);
    eIv.setAutoPadding(false);
    const encIv = Buffer.concat([eIv.update(iv), eIv.final()]);
    const eBody = crypto.createCipheriv("aes-256-cbc", key, iv);
    const encBody = Buffer.concat([eBody.update(vsza), eBody.final()]);
    const decoded = decryptAndDecompressSteamChunk(Buffer.concat([encIv, encBody]), key, plain.length);
    expect(decoded.equals(plain)).toBe(true);
  });
});

// pack-zip.ts — deterministic ZIP writing/extraction + sorted tree walk for pack-patcher.ts (E1.1 split so pack-patcher.ts stays <= 1,000 lines).
import {
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  realpathSync,
  statSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import { deflateRawSync, inflateRawSync } from "node:zlib";
import { Failure } from "./kit/run.ts";

export function walkFilesSorted(root: string, dir: string = root, visited: Set<string> = new Set()): string[] {
  if (!existsSync(dir)) return [];
  // Follow symlinks (a linked `.pak` must be audited by its link name, not
  // skipped) while refusing to recurse through a directory cycle.
  try {
    const real = realpathSync(dir);
    if (visited.has(real)) return [];
    visited.add(real);
  } catch { /* dangling/unreadable dir: fall through to readdir failure below */ }
  const out: string[] = [];
  for (const ent of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, ent.name);
    let isDir = ent.isDirectory();
    let isFile = ent.isFile();
    if (ent.isSymbolicLink()) {
      try {
        const st = statSync(full);
        isDir = st.isDirectory();
        isFile = st.isFile();
      } catch {
        continue; // dangling link: no file content to package or audit
      }
    }
    if (isDir) {
      out.push(...walkFilesSorted(root, full, visited));
    } else if (isFile) {
      out.push(path.relative(root, full).replace(/\\/g, "/"));
    }
  }
  out.sort();
  return out;
}


// IEEE 802.3 CRC-32 lookup table for deterministic standard ZIP archives.
const CRC32_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let i = 0; i < 256; i++) {
    let c = i;
    for (let k = 0; k < 8; k++) {
      c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    table[i] = c >>> 0;
  }
  return table;
})();

function crc32(buf: Uint8Array): number {
  let c = 0xffffffff;
  for (let i = 0; i < buf.length; i++) {
    c = CRC32_TABLE[(c ^ buf[i]) & 0xff] ^ (c >>> 8);
  }
  return (c ^ 0xffffffff) >>> 0;
}

/** Write a deterministic standard Deflate ZIP archive of all files inside `sourceDir` (forward-slash paths). */
export function writeReleaseZip(sourceDir: string, zipOutPath: string): {
  bytes: number;
  entries: string[];
} {
  const rels = walkFilesSorted(sourceDir);
  if (rels.length === 0) {
    throw new Failure(`Cannot create empty ZIP from ${sourceDir}`, 1);
  }

  const localParts: Buffer[] = [];
  const centralParts: Buffer[] = [];
  let offset = 0;

  // Deterministic DOS timestamp (2026-01-01 00:00:00) for reproducible release builds.
  const dosTime = 0;
  const dosDate = ((2026 - 1980) << 9) | (1 << 5) | 1;

  for (const rel of rels) {
    const raw = readFileSync(path.join(sourceDir, rel));
    const nameBuf = Buffer.from(rel.replace(/\\/g, "/"), "utf8");
    const checksum = crc32(raw);
    const deflated = deflateRawSync(raw, { level: 9 });
    const useDeflate = deflated.length < raw.length;
    const method = useDeflate ? 8 : 0;
    const payload = useDeflate ? deflated : raw;

    const localHdr = Buffer.alloc(30);
    localHdr.writeUInt32LE(0x04034b50, 0); // local file header signature
    localHdr.writeUInt16LE(20, 4); // version needed to extract (2.0)
    localHdr.writeUInt16LE(0x0800, 6); // UTF-8 filename flag
    localHdr.writeUInt16LE(method, 8);
    localHdr.writeUInt16LE(dosTime, 10);
    localHdr.writeUInt16LE(dosDate, 12);
    localHdr.writeUInt32LE(checksum, 14);
    localHdr.writeUInt32LE(payload.length, 18);
    localHdr.writeUInt32LE(raw.length, 22);
    localHdr.writeUInt16LE(nameBuf.length, 26);
    localHdr.writeUInt16LE(0, 28); // extra field length

    localParts.push(localHdr, nameBuf, payload);

    const centralHdr = Buffer.alloc(46);
    centralHdr.writeUInt32LE(0x02014b50, 0); // central file header signature
    centralHdr.writeUInt16LE(20, 4); // version made by
    centralHdr.writeUInt16LE(20, 6); // version needed
    centralHdr.writeUInt16LE(0x0800, 8); // UTF-8 filename flag
    centralHdr.writeUInt16LE(method, 10);
    centralHdr.writeUInt16LE(dosTime, 12);
    centralHdr.writeUInt16LE(dosDate, 14);
    centralHdr.writeUInt32LE(checksum, 16);
    centralHdr.writeUInt32LE(payload.length, 20);
    centralHdr.writeUInt32LE(raw.length, 24);
    centralHdr.writeUInt16LE(nameBuf.length, 28);
    centralHdr.writeUInt16LE(0, 30); // extra len
    centralHdr.writeUInt16LE(0, 32); // comment len
    centralHdr.writeUInt16LE(0, 34); // disk start
    centralHdr.writeUInt16LE(0, 36); // internal attrs
    centralHdr.writeUInt32LE(0, 38); // external attrs
    centralHdr.writeUInt32LE(offset, 42);

    centralParts.push(centralHdr, nameBuf);
    offset += localHdr.length + nameBuf.length + payload.length;
  }

  const centralDirBuf = Buffer.concat(centralParts);
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0); // end of central dir signature
  eocd.writeUInt16LE(0, 4);
  eocd.writeUInt16LE(0, 6);
  eocd.writeUInt16LE(rels.length, 8);
  eocd.writeUInt16LE(rels.length, 10);
  eocd.writeUInt32LE(centralDirBuf.length, 12);
  eocd.writeUInt32LE(offset, 16);
  eocd.writeUInt16LE(0, 20);

  mkdirSync(path.dirname(zipOutPath), { recursive: true });
  const zipBuf = Buffer.concat([...localParts, centralDirBuf, eocd]);
  writeFileSync(zipOutPath, zipBuf);
  return { bytes: zipBuf.length, entries: rels };
}

/** Pure-TS standard ZIP extractor (reads EOCD -> Central Directory -> Local File Headers + CRC-32 check). */
export function extractZipPortable(zipOutPath: string, destDir: string): void {
  const buf = readFileSync(zipOutPath);
  // Locate End of Central Directory (0x06054b50)
  let eocdOff = -1;
  for (let i = buf.length - 22; i >= Math.max(0, buf.length - 65557); i--) {
    if (buf.readUInt32LE(i) === 0x06054b50) {
      eocdOff = i;
      break;
    }
  }
  if (eocdOff < 0) throw new Failure(`Invalid ZIP (missing EOCD): ${zipOutPath}`, 1);

  const entryCount = buf.readUInt16LE(eocdOff + 10);
  let cdOff = buf.readUInt32LE(eocdOff + 16);

  for (let i = 0; i < entryCount; i++) {
    if (buf.readUInt32LE(cdOff) !== 0x02014b50) {
      throw new Failure(`Invalid ZIP central directory header at ${cdOff}`, 1);
    }
    const method = buf.readUInt16LE(cdOff + 10);
    const expectedCrc = buf.readUInt32LE(cdOff + 16);
    const compSize = buf.readUInt32LE(cdOff + 20);
    const uncompSize = buf.readUInt32LE(cdOff + 24);
    const nameLen = buf.readUInt16LE(cdOff + 28);
    const extraLen = buf.readUInt16LE(cdOff + 30);
    const commentLen = buf.readUInt16LE(cdOff + 32);
    const localOff = buf.readUInt32LE(cdOff + 42);
    const relName = buf.subarray(cdOff + 46, cdOff + 46 + nameLen).toString("utf8");
    cdOff += 46 + nameLen + extraLen + commentLen;

    if (buf.readUInt32LE(localOff) !== 0x04034b50) {
      throw new Failure(`Invalid ZIP local header for ${relName}`, 1);
    }
    const lNameLen = buf.readUInt16LE(localOff + 26);
    const lExtraLen = buf.readUInt16LE(localOff + 28);
    const dataStart = localOff + 30 + lNameLen + lExtraLen;
    const compData = buf.subarray(dataStart, dataStart + compSize);
    const rawData =
      method === 0
        ? compData
        : method === 8
          ? inflateRawSync(compData)
          : (() => {
              throw new Failure(`Unsupported ZIP compression method ${method} for ${relName}`, 1);
            })();
    if (rawData.length !== uncompSize || crc32(rawData) !== expectedCrc) {
      throw new Failure(`ZIP CRC/size mismatch for ${relName}`, 1);
    }
    const outPath = path.join(destDir, relName);
    mkdirSync(path.dirname(outPath), { recursive: true });
    writeFileSync(outPath, rawData);
  }
}


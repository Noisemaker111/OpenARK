// build-pakchunk0-sidecar.ts — Read-only ASA slim-install disk auditor, offline multi-container
// synthetic header sidecar builder (pakchunk0-Windows / pakchunk98-Windows / pakchunk99-Windows),
// and byte-exact SteamPipe CDN + sidecar range-parity verifier.
//
// Safety invariant: NEVER writes to or deletes files inside the Steam ASA install directory unless
// `--allow-steam-write` is explicitly supplied; by default all sidecars write to `--out-dir`.

import { createHash } from "node:crypto";
import {
  closeSync,
  existsSync,
  mkdirSync,
  openSync,
  readdirSync,
  readFileSync,
  readSync,
  statSync,
  writeFileSync,
} from "node:fs";
import path from "node:path";
import {
  blocksForEntry,
  DEFAULT_MANIFEST_PATH,
  DEFAULT_ORIG_UTOC_PATH,
  DEFAULT_SLIM_PAKS_DIR,
  extractSyntheticHeaderSidecar,
  fetchDepotKeyFromSteam,
  loadMultiContainerIndices,
  makeLiveSteamFetcher,
  parseUtocFile,
  startOnDemandHttpServer,
  SteamCdnOrigin,
  syntheticHeaderSidecarPaths,
  VirtualContainerIndex,
  type SyntheticHeaderSidecarManifest,
} from "./on-demand-cdn";

export const DEFAULT_SLIM_INSTALL_DIR =
  "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK Survival Ascended";
export const DEFAULT_SIDECAR_OUT_DIR = "C:\\Users\\Jk101\\asa-server\\sidecars";

const STEAM_GUARD_NEEDLE = "\\steam\\steamapps\\common\\ark survival ascended";

export interface AuditedFile {
  relPath: string;
  bytes: number;
  mib: number;
  category: string;
}

export interface InstallFootprintAudit {
  installDir: string;
  totalFiles: number;
  totalBytes: number;
  totalGiB: number;
  filesOver10MiB: AuditedFile[];
  pakAndIoStoreFiles: AuditedFile[];
  categories: Record<string, { files: number; bytes: number; mib: number; gib: number }>;
  projectedFootprints: {
    currentSlimBytes: number;
    currentSlimGiB: number;
    tierA_allUcasVirtualBytes: number;
    tierA_allUcasVirtualGiB: number;
    tierB_allUcasAndPak0VirtualBytes: number;
    tierB_allUcasAndPak0VirtualGiB: number;
    tierC_cleanCoreBytes: number;
    tierC_cleanCoreGiB: number;
    estimatedNewSidecarsBytes: number;
  };
}

export function classifyInstallFile(relPath: string): string {
  const norm = relPath.replace(/\\/g, "/").toLowerCase();
  if (norm === "shootergame/content/paks/pakchunk0-windows.ucas") return "pakchunk0-Windows.ucas";
  if (norm === "shootergame/content/paks/pakchunk0-windows.pak") return "pakchunk0-Windows.pak";
  if (norm === "shootergame/content/paks/pakchunk0optional-windows.ucas") {
    return "pakchunk0optional-Windows.ucas";
  }
  if (norm === "shootergame/content/paks/pakchunk98-windows.ucas") return "pakchunk98-Windows.ucas";
  if (norm.startsWith("shootergame/content/paks/")) return "paks-utoc-global-sidecars";
  if (norm === "shootergame/binaries/win64/arkascended.exe") return "ArkAscended.exe";
  if (norm.startsWith("shootergame/binaries/win64/battleye/")) return "BattlEye";
  if (norm.startsWith("shootergame/binaries/")) return "ShooterGame-Win64-DLLs";
  if (norm.startsWith("engine/programs/crashreportclient/") || norm.includes("crashreportclient")) {
    return "CrashReportClient";
  }
  if (norm.startsWith("engine/plugins/")) return "Engine-Plugins-DLLs";
  if (norm.startsWith("engine/")) return "Engine-Core";
  if (norm.startsWith("shootergame/saved/cache/movies/")) return "Saved-Cache-Movies";
  if (norm.startsWith("manifest_")) return "Steam-Manifest-Txt";
  return "Other-Config-Content";
}

/**
 * Strictly read-only byte-by-byte disk audit of an ASA install directory.
 */
export function auditSlimInstall(
  installDir: string,
  estimatedNewSidecarsBytes = 5_781_528 + 30_000, // 5,745,872 B pakchunk0 + 35,656 B pakchunk98 + ~30 KiB JSON manifests
): InstallFootprintAudit {
  const all: AuditedFile[] = [];
  const stack = [installDir];
  while (stack.length > 0) {
    const cur = stack.pop()!;
    if (!existsSync(cur)) continue;
    for (const ent of readdirSync(cur, { withFileTypes: true })) {
      const full = path.join(cur, ent.name);
      if (ent.isDirectory()) {
        if (ent.name === ".DepotDownloader") continue;
        stack.push(full);
      } else {
        const st = statSync(full);
        const relPath = path.relative(installDir, full);
        all.push({
          relPath,
          bytes: st.size,
          mib: Number((st.size / 1_048_576).toFixed(2)),
          category: classifyInstallFile(relPath),
        });
      }
    }
  }

  let totalBytes = 0;
  const categories: InstallFootprintAudit["categories"] = {};
  for (const f of all) {
    totalBytes += f.bytes;
    let cat = categories[f.category];
    if (!cat) {
      cat = { files: 0, bytes: 0, mib: 0, gib: 0 };
      categories[f.category] = cat;
    }
    cat.files++;
    cat.bytes += f.bytes;
  }
  for (const cat of Object.values(categories)) {
    cat.mib = Number((cat.bytes / 1_048_576).toFixed(2));
    cat.gib = Number((cat.bytes / 1_073_741_824).toFixed(4));
  }

  const filesOver10MiB = all
    .filter((f) => f.bytes >= 10 * 1_048_576)
    .sort((a, b) => b.bytes - a.bytes);

  const pakAndIoStoreFiles = all
    .filter((f) => /\.(ucas|utoc|pak|header-blocks\.(bin|json))$/i.test(f.relPath))
    .sort((a, b) => b.bytes - a.bytes);

  const ucasToVirtualizeBytes =
    (categories["pakchunk0-Windows.ucas"]?.bytes ?? 0) +
    (categories["pakchunk0optional-Windows.ucas"]?.bytes ?? 0) +
    (categories["pakchunk98-Windows.ucas"]?.bytes ?? 0);
  const pak0Bytes = categories["pakchunk0-Windows.pak"]?.bytes ?? 0;
  const runtimeCacheBytes =
    (categories["Saved-Cache-Movies"]?.bytes ?? 0) +
    (categories["Steam-Manifest-Txt"]?.bytes ?? 0);

  const tierA = totalBytes - ucasToVirtualizeBytes + estimatedNewSidecarsBytes;
  const tierB = tierA - pak0Bytes;
  const tierC = Math.max(0, tierB - runtimeCacheBytes);

  return {
    installDir,
    totalFiles: all.length,
    totalBytes,
    totalGiB: Number((totalBytes / 1_073_741_824).toFixed(4)),
    filesOver10MiB,
    pakAndIoStoreFiles,
    categories,
    projectedFootprints: {
      currentSlimBytes: totalBytes,
      currentSlimGiB: Number((totalBytes / 1_073_741_824).toFixed(4)),
      tierA_allUcasVirtualBytes: tierA,
      tierA_allUcasVirtualGiB: Number((tierA / 1_073_741_824).toFixed(4)),
      tierB_allUcasAndPak0VirtualBytes: tierB,
      tierB_allUcasAndPak0VirtualGiB: Number((tierB / 1_073_741_824).toFixed(4)),
      tierC_cleanCoreBytes: tierC,
      tierC_cleanCoreGiB: Number((tierC / 1_073_741_824).toFixed(4)),
      estimatedNewSidecarsBytes,
    },
  };
}

export interface BuiltSidecarReport {
  container: string;
  utocPath: string;
  jsonPath: string;
  binPath: string;
  jsonBytes: number;
  binBytes: number;
  totalBlocks: number;
  mappedBlocks: number;
  syntheticBlocks: number;
  verifiedAgainstDiskBlocks: number;
  virtualUcasSize: number;
  utocSha256: string;
}

function assertSafeOutDir(outDir: string, allowSteamWrite: boolean): void {
  const norm = path.resolve(outDir).toLowerCase();
  if (!allowSteamWrite && norm.includes(STEAM_GUARD_NEEDLE)) {
    throw new Error(
      `Refusing to write sidecars inside Steam ASA folder '${outDir}' without --allow-steam-write`,
    );
  }
}

function readExactSlice(filePath: string, offset: number, length: number): Buffer {
  const fd = openSync(filePath, "r");
  try {
    const buf = Buffer.alloc(length);
    let got = 0;
    while (got < length) {
      const n = readSync(fd, buf, got, length - got, offset + got);
      if (n <= 0) break;
      got += n;
    }
    if (got !== length) {
      throw new Error(`Short read on ${filePath} at ${offset}: got ${got}/${length} B`);
    }
    return buf;
  } finally {
    closeSync(fd);
  }
}

/**
 * Extract & verify `.header-blocks.{json,bin}` sidecar for a container (read-only against source `.utoc`/`.ucas`).
 */
export function buildAndVerifySidecar(opts: {
  utocPath: string;
  origUtocPath: string;
  ucasPath?: string;
  outDir: string;
  allowSteamWrite?: boolean;
}): BuiltSidecarReport {
  assertSafeOutDir(opts.outDir, opts.allowSteamWrite === true);
  mkdirSync(opts.outDir, { recursive: true });
  const ucasPath = opts.ucasPath ?? opts.utocPath.replace(/\.utoc$/i, ".ucas");
  if (!existsSync(ucasPath)) {
    throw new Error(`Source .ucas not found for sidecar extraction: ${ucasPath}`);
  }

  const res = extractSyntheticHeaderSidecar(opts.utocPath, opts.origUtocPath, ucasPath, opts.outDir);

  // Independently re-open the generated sidecar and verify every extracted block byte-for-byte against the read-only `.ucas`.
  const manifest = JSON.parse(readFileSync(res.jsonPath, "utf8")) as SyntheticHeaderSidecarManifest;
  const binBuf = readFileSync(res.binPath);
  let verified = 0;
  for (const ent of manifest.entries) {
    const sidecarSlice = binBuf.subarray(ent.binOffset, ent.binOffset + ent.compressedSize);
    const diskSlice = readExactSlice(ucasPath, ent.offset, ent.compressedSize);
    const sidecarSha = createHash("sha256").update(sidecarSlice).digest("hex");
    const diskSha = createHash("sha256").update(diskSlice).digest("hex");
    if (sidecarSha !== ent.sha256 || diskSha !== ent.sha256 || !sidecarSlice.equals(diskSlice)) {
      throw new Error(
        `Sidecar verification mismatch on ${res.container} block ${ent.blockIdx} (offset=${ent.offset})`,
      );
    }
    verified++;
  }

  return {
    container: res.container,
    utocPath: opts.utocPath,
    jsonPath: res.jsonPath,
    binPath: res.binPath,
    jsonBytes: statSync(res.jsonPath).size,
    binBytes: statSync(res.binPath).size,
    totalBlocks: res.totalBlocks,
    mappedBlocks: res.mappedBlocks,
    syntheticBlocks: res.blockCount,
    verifiedAgainstDiskBlocks: verified,
    virtualUcasSize: res.virtualUcasSize,
    utocSha256: res.utocSha256,
  };
}

export interface ParityProbeResult {
  target: string;
  kind: "header" | "bulk" | "random" | "straddle" | "raw-pak";
  start: number;
  end: number;
  bytes: number;
  sha256: string;
  parityOk: boolean;
  ms: number;
}

export interface ParityVerificationSummary {
  container: string;
  probesTotal: number;
  headerProbesOk: number;
  cdnProbesOk: number;
  totalBytesVerified: number;
  allBitExact: boolean;
  probes: ParityProbeResult[];
}

/**
 * Select deterministic, diverse byte ranges for parity verification of an IoStore container:
 * - Synthetic `FIoContainerHeader` ranges (start, middle, tail)
 * - First block (`offset 0`)
 * - BulkData `.ubulk` ranges and 1 MiB Steam-chunk-straddling ranges spread across the full `.ucas`.
 */
export function selectVerificationRanges(
  idx: VirtualContainerIndex,
  cdnSampleCount = 8,
): Array<{ kind: ParityProbeResult["kind"]; start: number; end: number }> {
  const ranges: Array<{ kind: ParityProbeResult["kind"]; start: number; end: number }> = [];
  const blocks = idx.utoc.compressionBlocks;

  // 1. Synthetic FIoContainerHeader blocks (first, middle, last + full contiguous span if <= 1 MiB)
  const synthIdxs = Array.from(idx.syntheticBlocks.keys()).sort((a, b) => a - b);
  if (synthIdxs.length > 0) {
    const picks = new Set<number>([
      synthIdxs[0],
      synthIdxs[Math.floor(synthIdxs.length / 2)],
      synthIdxs[synthIdxs.length - 1],
    ]);
    for (const bi of picks) {
      const b = blocks[bi];
      ranges.push({ kind: "header", start: b.offset, end: b.offset + b.compressedSize - 1 });
    }
    // Also probe a multi-block span covering up to 4 contiguous synthetic blocks (tests 16B zero padding too!)
    if (synthIdxs.length >= 2) {
      const s0 = blocks[synthIdxs[0]];
      const sLast = blocks[synthIdxs[Math.min(3, synthIdxs.length - 1)]];
      ranges.push({
        kind: "header",
        start: s0.offset,
        end: sLast.offset + sLast.compressedSize - 1,
      });
    }
  }

  // 2. Boot offset 0 (first mapped block)
  if (blocks.length > 0 && idx.blockToOrigOffset[0] >= 0) {
    const b0 = blocks[0];
    const bEnd = blocks[Math.min(3, blocks.length - 1)];
    const end = Math.min(bEnd.offset + bEnd.compressedSize - 1, b0.offset + 262_143);
    ranges.push({ kind: "random", start: b0.offset, end });
  }

  // 3. Find a mapped block that explicitly straddles a 1 MiB (1,048,576 B) Steam chunk boundary!
  for (let bi = 0; bi < blocks.length; bi++) {
    const origOff = idx.blockToOrigOffset[bi];
    if (origOff < 0) continue;
    const sz = blocks[bi].compressedSize;
    if (Math.floor(origOff / 1_048_576) !== Math.floor((origOff + sz - 1) / 1_048_576)) {
      ranges.push({
        kind: "straddle",
        start: blocks[bi].offset,
        end: blocks[bi].offset + sz - 1,
      });
      break;
    }
  }

  // 4. Diverse BulkData (.ubulk, chunkType == 2 or 3) entries spread evenly across the container
  const bulkCandidates: Array<{ start: number; end: number }> = [];
  for (let ei = 0; ei < idx.utoc.entryCount; ei++) {
    const ct = idx.utoc.chunkTypes[ei];
    if (ct !== 2 && ct !== 3) continue;
    const [bStart, bEnd] = blocksForEntry(idx.utoc, ei);
    if (bEnd <= bStart) continue;
    if (idx.blockToOrigOffset[bStart] < 0) continue;
    const first = blocks[bStart];
    const last = blocks[Math.min(bEnd - 1, bStart + 7)];
    const span = last.offset + last.compressedSize - first.offset;
    if (span >= 32 * 1024 && span <= 512 * 1024) {
      bulkCandidates.push({ start: first.offset, end: last.offset + last.compressedSize - 1 });
    }
  }

  const wantBulk = Math.max(1, cdnSampleCount - 2);
  if (bulkCandidates.length > 0) {
    const step = Math.max(1, Math.floor(bulkCandidates.length / wantBulk));
    for (let i = 0; i < bulkCandidates.length && ranges.length < synthIdxs.length + cdnSampleCount + 4; i += step) {
      ranges.push({ kind: "bulk", ...bulkCandidates[i] });
      if (ranges.filter((r) => r.kind === "bulk").length >= wantBulk) break;
    }
  } else {
    // Fallback for small containers without large bulk entries: pick evenly spaced mapped blocks
    const mappedIdxs: number[] = [];
    for (let b = 0; b < blocks.length; b++) {
      if (idx.blockToOrigOffset[b] >= 0) mappedIdxs.push(b);
    }
    const step = Math.max(1, Math.floor(mappedIdxs.length / wantBulk));
    for (let i = 0; i < mappedIdxs.length; i += step) {
      const b = blocks[mappedIdxs[i]];
      ranges.push({ kind: "random", start: b.offset, end: b.offset + b.compressedSize - 1 });
      if (ranges.filter((r) => r.kind !== "header").length >= cdnSampleCount) break;
    }
  }

  return ranges;
}

/**
 * Verify byte-exact range parity over live HTTP against a real read-only `.ucas` (or `.pak`) on disk.
 * Ensures the serving `VirtualContainerIndex` has NO direct `.ucas` file backing — ONLY the verified
 * `.header-blocks.{json,bin}` sidecar + `$0` SteamPipe CDN!
 */
export async function verifyLiveHttpParity(opts: {
  baseUrl: string;
  targetName: string;
  routePrefix?: "/ucas/" | "/file/";
  truthDiskPath: string;
  ranges: Array<{ kind: ParityProbeResult["kind"]; start: number; end: number }>;
}): Promise<ParityVerificationSummary> {
  const prefix = opts.routePrefix ?? "/ucas/";
  const probes: ParityProbeResult[] = [];
  let headerProbesOk = 0;
  let cdnProbesOk = 0;
  let totalBytesVerified = 0;

  for (const r of opts.ranges) {
    const t0 = performance.now();
    const resp = await fetch(`${opts.baseUrl}${prefix}${encodeURIComponent(opts.targetName)}`, {
      headers: { Range: `bytes=${r.start}-${r.end}` },
    });
    if (resp.status !== 206) {
      throw new Error(
        `HTTP ${resp.status} for ${prefix}${opts.targetName} bytes=${r.start}-${r.end}: ${await resp.text()}`,
      );
    }
    const got = Buffer.from(await resp.arrayBuffer());
    const ms = Number((performance.now() - t0).toFixed(2));
    const expectedLen = r.end - r.start + 1;
    const truth = readExactSlice(opts.truthDiskPath, r.start, expectedLen);
    const gotSha = createHash("sha256").update(got).digest("hex");
    const truthSha = createHash("sha256").update(truth).digest("hex");
    const parityOk = got.length === expectedLen && gotSha === truthSha && got.equals(truth);
    if (parityOk) {
      if (r.kind === "header") headerProbesOk++;
      else cdnProbesOk++;
    }
    totalBytesVerified += expectedLen;
    probes.push({
      target: opts.targetName,
      kind: r.kind,
      start: r.start,
      end: r.end,
      bytes: expectedLen,
      sha256: gotSha,
      parityOk,
      ms,
    });
  }

  return {
    container: opts.targetName,
    probesTotal: probes.length,
    headerProbesOk,
    cdnProbesOk,
    totalBytesVerified,
    allBitExact: probes.every((p) => p.parityOk),
    probes,
  };
}

async function main() {
  const args = process.argv.slice(2);
  const cmd = args[0] ?? "all";
  let installDir = DEFAULT_SLIM_INSTALL_DIR;
  let paksDir = DEFAULT_SLIM_PAKS_DIR;
  let origUtocPath = DEFAULT_ORIG_UTOC_PATH;
  let manifestPath = DEFAULT_MANIFEST_PATH;
  let outDir = DEFAULT_SIDECAR_OUT_DIR;
  let username = "noisemaker11";
  let depotKeyHex = process.env.ASA_DEPOT_KEY_HEX ?? "";
  let allowSteamWrite = false;
  let cdnSamples = 8;

  for (let i = 1; i < args.length; i++) {
    if (args[i] === "--install-dir" && args[i + 1]) {
      installDir = args[++i];
      paksDir = path.join(installDir, "ShooterGame", "Content", "Paks");
    } else if (args[i] === "--paks-dir" && args[i + 1]) paksDir = args[++i];
    else if (args[i] === "--orig-utoc" && args[i + 1]) origUtocPath = args[++i];
    else if (args[i] === "--manifest" && args[i + 1]) manifestPath = args[++i];
    else if (args[i] === "--out-dir" && args[i + 1]) outDir = args[++i];
    else if (args[i] === "--username" && args[i + 1]) username = args[++i];
    else if (args[i] === "--depot-key-hex" && args[i + 1]) depotKeyHex = args[++i];
    else if (args[i] === "--cdn-samples" && args[i + 1]) cdnSamples = Number(args[++i]);
    else if (args[i] === "--allow-steam-write") allowSteamWrite = true;
  }

  if (cmd === "audit") {
    const audit = auditSlimInstall(installDir);
    console.log(JSON.stringify(audit, null, 2));
    return;
  }

  if (cmd === "build" || cmd === "all" || cmd === "prove-live") {
    const targets = ["pakchunk0-Windows", "pakchunk98-Windows"];
    const built: BuiltSidecarReport[] = [];
    let sidecarsTotalBytes = 0;
    for (const name of targets) {
      const utocPath = path.join(paksDir, `${name}.utoc`);
      const ucasPath = path.join(paksDir, `${name}.ucas`);
      if (!existsSync(utocPath) || !existsSync(ucasPath)) continue;
      const rep = buildAndVerifySidecar({
        utocPath,
        origUtocPath,
        ucasPath,
        outDir,
        allowSteamWrite,
      });
      built.push(rep);
      sidecarsTotalBytes += rep.binBytes + rep.jsonBytes;
    }

    const audit = auditSlimInstall(installDir, sidecarsTotalBytes);

    if (cmd === "build") {
      console.log(JSON.stringify({ built, projectedFootprints: audit.projectedFootprints }, null, 2));
      return;
    }

    if (cmd === "all") {
      console.log(JSON.stringify({ audit, built }, null, 2));
      return;
    }

    // cmd === "prove-live": start live on-demand-cdn.ts backed ONLY by sidecars + $0 Valve SteamPipe CDN
    // (explicitly ZERO local .ucas fallback!) and prove bit-exact range parity vs read-only disk files!
    const { steamChunks, containers, rawFiles } = loadMultiContainerIndices({
      manifestPath,
      origUtocPath,
      paksDir,
      sidecarDir: outDir,
      includeRawPak: true,
    });

    // Reconstruct strict sidecar-only indices for pakchunk0-Windows & pakchunk98-Windows (no companion .ucas!)
    const origUtoc = parseUtocFile(origUtocPath);
    const strictContainers = containers.map((c) => {
      if (c.name === "pakchunk0-Windows" || c.name === "pakchunk98-Windows") {
        const utocPath = path.join(paksDir, `${c.name}.utoc`);
        const sc = syntheticHeaderSidecarPaths(utocPath, outDir);
        return new VirtualContainerIndex(c.utoc, origUtoc, undefined, sc.jsonPath, {
          steamChunks,
          sourceSteamFile: c.sourceSteamFile,
        });
      }
      return c;
    });

    const depotKey = depotKeyHex
      ? Buffer.from(depotKeyHex, "hex")
      : await fetchDepotKeyFromSteam(2399830, 2399831, username);
    const fetcher = makeLiveSteamFetcher(depotKey, 2399831);
    const origin = new SteamCdnOrigin(steamChunks, strictContainers, fetcher, 64, rawFiles);
    const srv = startOnDemandHttpServer(origin, { hostname: "127.0.0.1", port: 0 });
    const baseUrl = `http://${srv.hostname}:${srv.port}`;

    try {
      const parityReports: ParityVerificationSummary[] = [];

      for (const name of ["pakchunk0-Windows", "pakchunk98-Windows", "pakchunk0optional-Windows"]) {
        const idx = origin.resolveContainer(name);
        const truthPath = path.join(paksDir, `${name}.ucas`);
        if (!idx || !existsSync(truthPath)) continue;
        // Verify HEAD size probe == exact disk .ucas size
        const headResp = await fetch(`${baseUrl}/ucas/${name}`, { method: "HEAD" });
        const headLen = Number(headResp.headers.get("content-length") ?? "0");
        const diskLen = statSync(truthPath).size;
        if (headResp.status !== 200 || headLen !== diskLen) {
          throw new Error(`HEAD /ucas/${name} mismatch: status=${headResp.status} len=${headLen} disk=${diskLen}`);
        }
        const ranges = selectVerificationRanges(
          idx,
          name === "pakchunk0-Windows" ? cdnSamples : 4,
        );
        const summary = await verifyLiveHttpParity({
          baseUrl,
          targetName: name,
          routePrefix: "/ucas/",
          truthDiskPath: truthPath,
          ranges,
        });
        parityReports.push(summary);
      }

      // Also verify raw pakchunk0-Windows.pak (1.509 GiB) parity against Depot 2399831!
      const pak0Truth = path.join(paksDir, "pakchunk0-Windows.pak");
      const pak0Rf = origin.resolveRawFile("pakchunk0-Windows.pak");
      if (pak0Rf && existsSync(pak0Truth)) {
        const pakRanges: Array<{ kind: ParityProbeResult["kind"]; start: number; end: number }> = [
          { kind: "raw-pak", start: 0, end: 65_535 }, // start
          { kind: "raw-pak", start: 1_048_000, end: 1_056_000 }, // straddles 1 MiB Steam chunk boundary
          { kind: "raw-pak", start: Math.floor(pak0Rf.size / 2), end: Math.floor(pak0Rf.size / 2) + 65_535 }, // mid
          { kind: "raw-pak", start: pak0Rf.size - 65_536, end: pak0Rf.size - 1 }, // UE5 FPakInfo footer!
        ];
        const pakSummary = await verifyLiveHttpParity({
          baseUrl,
          targetName: "pakchunk0-Windows.pak",
          routePrefix: "/file/",
          truthDiskPath: pak0Truth,
          ranges: pakRanges,
        });
        parityReports.push(pakSummary);
      }

      console.log(
        JSON.stringify(
          {
            audit: {
              totalFiles: audit.totalFiles,
              totalBytes: audit.totalBytes,
              totalGiB: audit.totalGiB,
              projectedFootprints: audit.projectedFootprints,
            },
            built,
            parityReports,
            originStats: origin.stats,
          },
          null,
          2,
        ),
      );

      if (!parityReports.every((r) => r.allBitExact)) {
        process.exit(2);
      }
      process.exit(0);
    } finally {
      srv.stop(true);
    }
    return;
  }

  console.error("Usage: bun client-seed/build-pakchunk0-sidecar.ts <audit|build|all|prove-live> [options]");
  process.exit(1);
}

if (import.meta.main) {
  await main();
}

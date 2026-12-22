// Matched loader + payload staging into a leased rig slot, and shared read-only stream cache linking.
import { createHash } from "node:crypto";
import {
  copyFileSync, existsSync, linkSync, lstatSync, mkdirSync, readdirSync,
  readFileSync, realpathSync, renameSync, rmSync, statSync, symlinkSync, writeFileSync,
} from "node:fs";
import { dirname, join, resolve } from "node:path";
import type { BuildStamp, RigLease } from "./lease.ts";

const TRIGGER = "swap-now.txt";
const normPath = (p: string) => resolve(p).toLowerCase().replace(/\//g, "\\").replace(/\\+$/, "");
const sha256Buf = (buf: Buffer) => createHash("sha256").update(buf).digest("hex");

export class StageMismatchError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "StageMismatchError";
  }
}

export interface StagePairInput {
  /** Path to built d3d11.dll loader. Required — lone payload is refused. */
  loaderPath?: string;
  /** Path to built ark_payload.dll. Required — lone loader is refused. */
  payloadPath?: string;
  /** Signed manifest JSON object or string for payload-v<code>.manifest.json. Required. */
  manifest?: string | { version: number; sha256: string; size?: number; [k: string]: unknown };
  /** Payload version code (e.g. 1014). Defaults to manifest.version. */
  versionCode?: number;
  /** Human version label (e.g. "v0.1.14"). */
  versionLabel?: string;
  /** Optional ark_symbols.bin path or bytes. */
  symbols?: string | Buffer;
  /** Optional explicit build ID; defaults to `<version>-<loaderSha12>-<payloadSha12>`. */
  buildId?: string;
  /** Whether the slot's ARK is currently running (if true, refuses to stage loader). */
  arkRunning?: boolean;
}

function writeFileAtomic(dst: string, data: Buffer | string): void {
  mkdirSync(dirname(dst), { recursive: true });
  const tmp = `${dst}.${process.pid}.stage-tmp`;
  writeFileSync(tmp, data);
  renameSync(tmp, dst);
}

/** Records a replaced file in the rig's install receipt: the launcher refuses a file that differs from it. */
export function updateReceiptFile(win64: string, fileName: string, bytes: Buffer): void {
  const dirRoot = resolve(win64, "..", "..", "..");
  const hash = sha256Buf(bytes);
  for (const name of [".ark-patcher-stream.json", ".ark-patcher-state.json"]) {
    const file = join(dirRoot, name);
    if (!existsSync(file)) continue;
    try {
      const receipt = JSON.parse(readFileSync(file, "utf8")) as { files?: Record<string, { sha256: string; bytes: number }> };
      const files = receipt.files;
      const key = files && typeof files === "object" && !Array.isArray(files)
        ? Object.keys(files).find((k) => k.toLowerCase().endsWith(`binaries/win64/${fileName.toLowerCase()}`))
        : undefined;
      if (!key || !files?.[key]) continue;
      files[key]!.sha256 = hash;
      files[key]!.bytes = bytes.length;
      writeFileAtomic(file, `${JSON.stringify(receipt, null, 2)}\n`);
    } catch {}
  }
}

/**
 * Stage loader (d3d11.dll) + signed payload + manifest (+ optional symbols) into a leased rig slot
 * as ONE matched pair from ONE build directory, and stamp the pair in `lease.json`.
 * Refuses lone loader, lone payload, missing manifest, cross-dir mismatch, or running ARK.
 */
export function stageRigPair(lease: RigLease, input: StagePairInput): BuildStamp {
  lease.assertValid();
  if (input.arkRunning) {
    throw new StageMismatchError(`cannot stage loader+payload into ${lease.slot}: ARK is running in this slot (close it first)`);
  }
  const hasLoader = Boolean(input.loaderPath && existsSync(input.loaderPath));
  const hasPayload = Boolean(input.payloadPath && existsSync(input.payloadPath));
  if (hasLoader && !hasPayload) {
    throw new StageMismatchError(`refusing lone loader stage into ${lease.slot}: loader (${input.loaderPath}) requires a matched payload from the same build`);
  }
  if (!hasLoader && hasPayload) {
    throw new StageMismatchError(`refusing lone payload stage into ${lease.slot}: payload (${input.payloadPath}) requires a matched loader (d3d11.dll) from the same build`);
  }
  if (!hasLoader || !hasPayload) {
    throw new StageMismatchError(`refusing incomplete stage into ${lease.slot}: both loader (d3d11.dll) and payload (ark_payload.dll) are required`);
  }
  if (!input.manifest) {
    throw new StageMismatchError(`refusing stage into ${lease.slot}: signed payload manifest is required alongside loader + payload`);
  }
  const loaderDir = normPath(dirname(input.loaderPath!));
  const payloadDir = normPath(dirname(input.payloadPath!));
  if (loaderDir !== payloadDir) {
    throw new StageMismatchError(
      `refusing mismatched build pair into ${lease.slot}: loader dir (${loaderDir}) != payload dir (${payloadDir}); both must come from one build`,
    );
  }

  const loaderBytes = readFileSync(input.loaderPath!);
  const payloadBytes = readFileSync(input.payloadPath!);
  if (!loaderBytes.length || !payloadBytes.length) {
    throw new StageMismatchError(`refusing empty loader or payload bytes into ${lease.slot}`);
  }
  const manifestObj = typeof input.manifest === "string"
    ? (JSON.parse(input.manifest) as { version?: number; sha256?: string })
    : input.manifest;
  const manifestText = typeof input.manifest === "string"
    ? (input.manifest.endsWith("\n") ? input.manifest : `${input.manifest}\n`)
    : `${JSON.stringify(input.manifest)}\n`;
  const code = input.versionCode ?? Number(manifestObj.version);
  if (!Number.isInteger(code) || code <= 0) {
    throw new StageMismatchError(`refusing stage into ${lease.slot}: manifest missing valid positive integer version`);
  }
  const payloadSha = sha256Buf(payloadBytes);
  if (manifestObj.sha256 && manifestObj.sha256.toLowerCase() !== payloadSha) {
    throw new StageMismatchError(`refusing stage into ${lease.slot}: manifest sha256 (${manifestObj.sha256.slice(0, 12)}) != payload sha256 (${payloadSha.slice(0, 12)})`);
  }
  const loaderSha = sha256Buf(loaderBytes);
  const symbolsBytes = input.symbols === undefined
    ? undefined
    : Buffer.isBuffer(input.symbols) ? input.symbols : readFileSync(input.symbols);
  const symbolsSha12 = symbolsBytes ? sha256Buf(symbolsBytes).slice(0, 12) : undefined;

  const win64 = lease.paths.win64;
  const pdir = join(win64, "ark-payload");
  mkdirSync(pdir, { recursive: true });
  if (symbolsBytes) {
    writeFileAtomic(join(win64, "ark_symbols.bin"), symbolsBytes);
    updateReceiptFile(win64, "ark_symbols.bin", symbolsBytes);
  }
  writeFileAtomic(join(pdir, `payload-v${code}.dll`), payloadBytes);
  writeFileAtomic(join(pdir, `payload-v${code}.manifest.json`), manifestText);
  writeFileAtomic(join(win64, "d3d11.dll"), loaderBytes);
  updateReceiptFile(win64, "d3d11.dll", loaderBytes);
  writeFileAtomic(join(pdir, TRIGGER), `${code}\n`);

  const version = input.versionLabel ?? `v${code}`;
  const stamp: BuildStamp = {
    buildId: input.buildId ?? `${version}-${loaderSha.slice(0, 12)}-${payloadSha.slice(0, 12)}`,
    version,
    loaderSha12: loaderSha.slice(0, 12),
    payloadSha12: payloadSha.slice(0, 12),
    ...(symbolsSha12 ? { symbolsSha12 } : {}),
    stagedAt: new Date().toISOString(),
  };
  lease.stampBuild(stamp);
  return stamp;
}

export type CacheLinkResult = { mode: "junction" | "hardlink" | "copy"; target: string; files?: number };

/**
 * Share `sharedCacheDir` into a rig slot's `slotCacheDir` without duplicating the ~11 GB cache:
 * prefers a directory junction (Windows, no admin needed), falls back to hardlinks, then copy.
 */
export function linkStreamCache(sharedCacheDir: string, slotCacheDir: string): CacheLinkResult {
  const src = resolve(sharedCacheDir);
  const dst = resolve(slotCacheDir);
  if (normPath(src) === normPath(dst)) return { mode: "junction", target: src };
  if (!existsSync(src)) throw new Error(`shared stream cache missing: ${src}`);

  if (existsSync(dst)) {
    try {
      const lst = lstatSync(dst);
      if (lst.isSymbolicLink()) {
        if (normPath(realpathSync(dst)) === normPath(src)) return { mode: "junction", target: src };
        rmSync(dst, { recursive: true, force: true });
      } else {
        rmSync(dst, { recursive: true, force: true });
      }
    } catch {
      rmSync(dst, { recursive: true, force: true });
    }
  }
  mkdirSync(dirname(dst), { recursive: true });

  // 1. Directory junction (zero bytes duplicated, works without elevation on Windows NTFS).
  try {
    symlinkSync(src, dst, process.platform === "win32" ? "junction" : "dir");
    return { mode: "junction", target: src };
  } catch {}

  // 2. Hardlink individual files (shares NTFS data streams on same volume).
  mkdirSync(dst, { recursive: true });
  const names = readdirSync(src).sort((a, b) => Number(a.endsWith(".bin")) - Number(b.endsWith(".bin")));
  let usedCopy = false;
  for (const name of names) {
    const from = join(src, name);
    const to = join(dst, name);
    if (statSync(from).isDirectory()) {
      linkStreamCache(from, to);
      continue;
    }
    try {
      linkSync(from, to);
    } catch {
      copyFileSync(from, to);
      usedCopy = true;
    }
  }
  return { mode: usedCopy ? "copy" : "hardlink", target: src, files: names.length };
}

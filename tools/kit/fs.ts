// fs.ts — Shared atomic-write / hashing / tree-walk / JSONL helpers for OpenARK tools.
// Canonical replacement for the per-tool write*Atomic copies in asa-render/tools/*.
import { createHash, randomUUID } from "node:crypto";
import { appendFileSync, existsSync, mkdirSync, readFileSync, readdirSync, renameSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";

/** SHA-256 hex digest of an in-memory buffer. */
export function sha256Buffer(buf: Uint8Array): string {
  return createHash("sha256").update(buf).digest("hex");
}

/** SHA-256 hex digest of a file's bytes. */
export function sha256File(filePath: string): string {
  return sha256Buffer(readFileSync(filePath));
}

/** Renames over a file. Windows refuses while anyone has it open, which for a small file is a moment, so it asks again for up to 2 s. */
function replaceFile(from: string, to: string): void {
  const until = Date.now() + 2000;
  for (;;) {
    try {
      return renameSync(from, to);
    } catch (err) {
      const held = process.platform === "win32" && ["EPERM", "EACCES", "EBUSY"].includes((err as NodeJS.ErrnoException).code ?? "");
      if (!held || Date.now() > until) throw err;
      Atomics.wait(new Int32Array(new SharedArrayBuffer(4)), 0, 0, 5);
    }
  }
}

/** Atomically write text: temp file in the same directory, then rename over the target. */
export function writeTextAtomic(filePath: string, text: string): void {
  const dir = path.dirname(path.resolve(filePath));
  mkdirSync(dir, { recursive: true });
  const tmpPath = path.join(dir, `.${path.basename(filePath)}.tmp-${process.pid}-${randomUUID()}`);
  try {
    writeFileSync(tmpPath, text, "utf8");
    replaceFile(tmpPath, filePath);
  } catch (err) {
    try { rmSync(tmpPath, { force: true }); } catch { /* best effort */ }
    throw err;
  }
}

/** Atomically write JSON (pretty-printed, trailing newline): temp file in the same dir, then rename. */
export function writeJsonAtomic(filePath: string, data: unknown, indent = 2): void {
  writeTextAtomic(filePath, `${JSON.stringify(data, null, indent)}\n`);
}

/**
 * Recursively list files under `root` as sorted, POSIX-style relative paths.
 * Mirrors the former install-thin/e2e-steam-clean walk: missing dir -> [].
 */
export function walkFilesSorted(root: string, dir: string = root): string[] {
  if (!existsSync(dir)) return [];
  const out: string[] = [];
  for (const ent of readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, ent.name);
    if (ent.isDirectory()) {
      out.push(...walkFilesSorted(root, full));
    } else if (ent.isFile()) {
      out.push(path.relative(root, full).replace(/\\/g, "/"));
    }
  }
  out.sort();
  return out;
}

/** Read a JSONL file tolerantly: missing file -> [], blank/malformed lines are skipped. */
export function readJsonl<T>(filePath: string): T[] {
  if (!existsSync(filePath)) return [];
  const out: T[] = [];
  for (const line of readFileSync(filePath, "utf8").split(/\r?\n/)) {
    if (!line.trim()) continue;
    try { out.push(JSON.parse(line) as T); } catch { /* tolerant: skip malformed line */ }
  }
  return out;
}

/** Append one JSON-encoded entry (plus newline) to a JSONL file, creating parent dirs. */
export function appendJsonl<T>(filePath: string, entry: T): void {
  mkdirSync(path.dirname(path.resolve(filePath)), { recursive: true });
  appendFileSync(filePath, `${JSON.stringify(entry)}\n`, "utf8");
}

/**
 * Append-only JSONL ledger with tolerant reads and key-based dedup.
 * `appendOnce` writes only when no existing entry carries the same key.
 */
export class JsonlLedger<T> {
  constructor(public readonly filePath: string) {}

  /** All parseable entries, in file order. */
  readAll(): T[] {
    return readJsonl<T>(this.filePath);
  }

  /** Append an entry unconditionally. */
  append(entry: T): void {
    appendJsonl(this.filePath, entry);
  }

  /** True when an existing entry has the same key (per `keyOf`). */
  has(keyValue: string, keyOf: (entry: T) => string): boolean {
    return this.readAll().some((e) => keyOf(e) === keyValue);
  }

  /**
   * Append `entry` only if its key is not already present.
   * Returns true when the entry was written, false when deduped away.
   */
  appendOnce(entry: T, keyOf: (entry: T) => string): boolean {
    const key = keyOf(entry);
    if (this.has(key, keyOf)) return false;
    this.append(entry);
    return true;
  }

  /** Entries deduped by key (first occurrence wins), in file order. */
  deduped(keyOf: (entry: T) => string): T[] {
    const seen = new Set<string>();
    return this.readAll().filter((e) => {
      const k = keyOf(e);
      if (seen.has(k)) return false;
      seen.add(k);
      return true;
    });
  }
}

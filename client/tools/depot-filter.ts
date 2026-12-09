// depot-filter.ts — Parses SteamRE/DepotDownloader -manifest-only output for ASA Depot 2399831 and builds selective -filelist filters.

import { readFileSync, writeFileSync } from "node:fs";

export interface ManifestEntry {
  size: number;
  chunks: number;
  sha1: string;
  flags: number;
  path: string;
}

export interface FilterConfig {
  /** Keep only English localization; drop non-English loc/movies/debug/unused pakchunks. */
  keepPakchunks: number[];
  dropMovies: boolean;
  dropNonEnglish: boolean;
  dropDebugAndCrash: boolean;
}

export const DEFAULT_ISLAND_FILTER: FilterConfig = {
  // Base pakchunk0 (+ global.utoc/ucas) holds TheIsland + core shared assets; pakchunk2..11 are other maps.
  keepPakchunks: [0],
  dropMovies: true,
  dropNonEnglish: true,
  dropDebugAndCrash: true,
};

/**
 * Parse DepotDownloader `-manifest-only` text format:
 * `          Size Chunks File SHA                                 Flags Name`
 * `   2137255840   2048 0123...abcd                                  0 ShooterGame\Content\Paks\pakchunk0-Windows.ucas`
 */
export function parseDepotManifest(text: string): ManifestEntry[] {
  const entries: ManifestEntry[] = [];
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("Content Manifest") || line.startsWith("Manifest ") || line.startsWith("Size ")) {
      continue;
    }
    const m = /^(\d+)\s+(\d+)\s+([0-9a-fA-F]{40})\s+(\d+)\s+(.+)$/.exec(line);
    if (!m) continue;
    entries.push({
      size: Number(m[1]),
      chunks: Number(m[2]),
      sha1: m[3].toLowerCase(),
      flags: Number(m[4]),
      path: m[5].trim().replaceAll("\\", "/"),
    });
  }
  return entries;
}

export function categorizePath(path: string): string {
  const low = path.toLowerCase();
  const pakMatch = /pakchunk(\d+)-/.exec(low);
  if (pakMatch) return `pakchunk${pakMatch[1]}`;
  if (low.includes("content/paks/global.")) return "paks-global";
  if (low.includes("content/movies/") || low.endsWith(".bk2") || low.endsWith(".mp4")) return "movies";
  if (low.includes("/localization/") || low.includes("/internationalization/")) return "localization";
  if (low.endsWith(".pdb") || low.includes("crashreportclient") || low.includes("sentry")) return "debug-crash";
  if (low.includes("battleye")) return "battleye";
  if (low.includes("/binaries/")) return "binaries";
  return "other";
}

export function shouldDownloadEntry(entry: ManifestEntry, cfg: FilterConfig): { keep: boolean; reason: string } {
  const low = entry.path.toLowerCase();
  const pakMatch = /pakchunk(\d+)-/.exec(low);
  if (pakMatch) {
    const num = Number(pakMatch[1]);
    if (!cfg.keepPakchunks.includes(num)) {
      return { keep: false, reason: `unused_pakchunk_${num}` };
    }
    return { keep: true, reason: "kept_pakchunk" };
  }
  if (cfg.dropMovies && (low.includes("content/movies/") || low.endsWith(".bk2") || low.endsWith(".mp4"))) {
    return { keep: false, reason: "movie" };
  }
  if (cfg.dropNonEnglish) {
    const nonEnLoc = /\/localization\/[^/]+\/(zh|ja|ko|ru|fr|de|es|pt|it|pl|tr|th|ar|nl|sv|cs|hu|vi|uk)/i;
    if (nonEnLoc.test(low)) {
      return { keep: false, reason: "non_english_loc" };
    }
  }
  if (cfg.dropDebugAndCrash && (low.endsWith(".pdb") || low.includes("crashreportclient") || low.includes("d3d12sdklayers"))) {
    return { keep: false, reason: "debug_or_crash" };
  }
  return { keep: true, reason: "core" };
}

export interface FilterSummary {
  totalBytes: number;
  keptBytes: number;
  skippedBytes: number;
  keptCount: number;
  skippedCount: number;
  byCategory: Record<string, { files: number; bytes: number }>;
  bySkipReason: Record<string, { files: number; bytes: number }>;
  filelistLines: string[];
}

export function buildSelectiveFilelist(entries: ManifestEntry[], cfg: FilterConfig): FilterSummary {
  let totalBytes = 0;
  let keptBytes = 0;
  let skippedBytes = 0;
  let keptCount = 0;
  let skippedCount = 0;
  const byCategory: Record<string, { files: number; bytes: number }> = {};
  const bySkipReason: Record<string, { files: number; bytes: number }> = {};
  const filelistLines: string[] = [];

  for (const e of entries) {
    totalBytes += e.size;
    const cat = categorizePath(e.path);
    byCategory[cat] ??= { files: 0, bytes: 0 };
    byCategory[cat].files++;
    byCategory[cat].bytes += e.size;

    const decision = shouldDownloadEntry(e, cfg);
    if (decision.keep) {
      keptCount++;
      keptBytes += e.size;
      filelistLines.push(e.path);
    } else {
      skippedCount++;
      skippedBytes += e.size;
      bySkipReason[decision.reason] ??= { files: 0, bytes: 0 };
      bySkipReason[decision.reason].files++;
      bySkipReason[decision.reason].bytes += e.size;
    }
  }

  return {
    totalBytes,
    keptBytes,
    skippedBytes,
    keptCount,
    skippedCount,
    byCategory,
    bySkipReason,
    filelistLines,
  };
}

if (import.meta.main) {
  const [manifestPath, outFilelist] = process.argv.slice(2);
  if (!manifestPath) {
    console.error("Usage: bun client/tools/depot-filter.ts <manifest.txt> [out-filelist.txt]");
    process.exit(1);
  }
  const text = readFileSync(manifestPath, "utf8");
  const entries = parseDepotManifest(text);
  const summary = buildSelectiveFilelist(entries, DEFAULT_ISLAND_FILTER);
  const gib = (b: number) => (b / (1024 ** 3)).toFixed(2);
  console.log(`Parsed ${entries.length} entries (${gib(summary.totalBytes)} GiB total)`);
  console.log(`Kept: ${summary.keptCount} files (${gib(summary.keptBytes)} GiB) | Skipped: ${summary.skippedCount} files (${gib(summary.skippedBytes)} GiB)`);
  for (const [k, v] of Object.entries(summary.byCategory).sort((a, b) => b[1].bytes - a[1].bytes)) {
    console.log(`  category ${k.padEnd(16)} ${String(v.files).padStart(5)} files  ${gib(v.bytes)} GiB`);
  }
  if (outFilelist) {
    writeFileSync(outFilelist, summary.filelistLines.join("\n") + "\n", "utf8");
    console.log(`Wrote selective DepotDownloader -filelist to ${outFilelist}`);
  }
}

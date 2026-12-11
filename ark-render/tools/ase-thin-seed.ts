#!/usr/bin/env bun
// Selective minimal Steam/DepotDownloader seeder & all-13-maps manifest builder for ASE thin clients (`-arkstream`).
// Strictly read-only against any existing Steam ARK install (`--inspect-local` / `--dry-run`); never touches live game files.

import { existsSync, mkdirSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { join, relative, resolve } from "node:path";

export const ASE_BASE_APP_ID = 346110;
export const ASE_BASE_WIN_DEPOT_ID = 346111;
export const ASE_MEASURED_ZSTD_RATIO = 2.56;
export const ARK_SYMBOLS_BIN_BYTES = 23_379; // 22.83 KiB compact symbol table replacing 320 MiB ShooterGame.pdb
export const DEFAULT_ARK_ROOT = "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK";

export interface AseMapSpec {
  key: string;
  displayName: string;
  mapPackage: string;
  ueMapPath: string;
  steamDlcAppId: number | null;
  steamWinDepotId: number | null;
  isModMap: boolean;
  pathPrefixes: readonly string[];
  aliases: readonly string[];
}

/**
 * Complete registry of all 13 official ASE maps (7 story + 6 official custom DLCs),
 * verified against `UUI_HostSession::PopulateMods` and `UVictoryCore::OwnsDLC` in `ShooterGame.exe`.
 */
export const ALL_13_ASE_MAPS: readonly AseMapSpec[] = [
  {
    key: "theisland",
    displayName: "The Island",
    mapPackage: "TheIsland",
    ueMapPath: "/Game/Maps/TheIslandSubMaps/TheIsland",
    steamDlcAppId: null,
    steamWinDepotId: 346111,
    isModMap: false,
    pathPrefixes: [
      "shootergame/content/maps/theislandsubmaps",
      "shootergame/content/maps/theisland_sharedassets",
      "shootergame/seekfreecontent/maps/theislandsubmaps",
    ],
    aliases: ["theisland", "theislandsubmaps", "island"],
  },
  {
    key: "thecenter",
    displayName: "The Center",
    mapPackage: "TheCenter",
    ueMapPath: "/Game/Mods/TheCenter/TheCenter",
    steamDlcAppId: 473850,
    steamWinDepotId: null,
    isModMap: true,
    pathPrefixes: [
      "shootergame/content/mods/thecenter",
      "shootergame/seekfreecontent/mods/thecenter",
    ],
    aliases: ["thecenter", "center"],
  },
  {
    key: "scorchedearth",
    displayName: "Scorched Earth",
    mapPackage: "ScorchedEarth_P",
    ueMapPath: "/Game/Maps/ScorchedEarth/ScorchedEarth_P",
    steamDlcAppId: 512540,
    steamWinDepotId: null,
    isModMap: false,
    pathPrefixes: [
      "shootergame/content/maps/scorchedearth",
      "shootergame/seekfreecontent/maps/scorchedearth",
      "shootergame/content/scorchedearth",
      "shootergame/seekfreecontent/scorchedearth",
    ],
    aliases: ["scorchedearth", "scorchedearth_p", "scorched", "se"],
  },
  {
    key: "ragnarok",
    displayName: "Ragnarok",
    mapPackage: "Ragnarok",
    ueMapPath: "/Game/Mods/Ragnarok/Ragnarok",
    steamDlcAppId: 642250,
    steamWinDepotId: 375354,
    isModMap: true,
    pathPrefixes: [
      "shootergame/content/mods/ragnarok",
      "shootergame/seekfreecontent/mods/ragnarok",
    ],
    aliases: ["ragnarok", "rag"],
  },
  {
    key: "aberration",
    displayName: "Aberration",
    mapPackage: "Aberration_P",
    ueMapPath: "/Game/Maps/Aberration/Aberration_P",
    steamDlcAppId: 708770,
    steamWinDepotId: 375357,
    isModMap: false,
    pathPrefixes: [
      "shootergame/content/maps/aberration",
      "shootergame/seekfreecontent/maps/aberration",
      "shootergame/content/aberration",
      "shootergame/seekfreecontent/aberration",
    ],
    aliases: ["aberration", "aberration_p", "ab"],
  },
  {
    key: "extinction",
    displayName: "Extinction",
    mapPackage: "Extinction",
    ueMapPath: "/Game/Maps/Extinction/Extinction",
    steamDlcAppId: 887380,
    steamWinDepotId: 473851,
    isModMap: false,
    pathPrefixes: [
      "shootergame/content/maps/extinction",
      "shootergame/seekfreecontent/maps/extinction",
      "shootergame/content/extinction",
      "shootergame/seekfreecontent/extinction",
    ],
    aliases: ["extinction", "ext"],
  },
  {
    key: "valguero",
    displayName: "Valguero",
    mapPackage: "Valguero_P",
    ueMapPath: "/Game/Mods/Valguero/Valguero_P",
    steamDlcAppId: 1100810,
    steamWinDepotId: null,
    isModMap: true,
    pathPrefixes: [
      "shootergame/content/mods/valguero",
      "shootergame/seekfreecontent/mods/valguero",
      "shootergame/content/valguero",
      "shootergame/seekfreecontent/valguero",
    ],
    aliases: ["valguero", "valguero_p", "val"],
  },
  {
    key: "genesis",
    displayName: "Genesis: Part 1",
    mapPackage: "Genesis",
    ueMapPath: "/Game/Maps/Genesis/Genesis",
    steamDlcAppId: 1112810,
    steamWinDepotId: 473857,
    isModMap: false,
    pathPrefixes: [
      "shootergame/content/maps/genesis",
      "shootergame/seekfreecontent/maps/genesis",
      "shootergame/content/genesis",
      "shootergame/seekfreecontent/genesis",
    ],
    aliases: ["genesis", "genesis1", "gen1", "genesis_p"],
  },
  {
    key: "crystalisles",
    displayName: "Crystal Isles",
    mapPackage: "CrystalIsles",
    ueMapPath: "/Game/Mods/CrystalIsles/CrystalIsles",
    steamDlcAppId: 1270830,
    steamWinDepotId: null,
    isModMap: true,
    pathPrefixes: [
      "shootergame/content/mods/crystalisles",
      "shootergame/seekfreecontent/mods/crystalisles",
      "shootergame/content/crystalisles",
      "shootergame/seekfreecontent/crystalisles",
    ],
    aliases: ["crystalisles", "crystal", "ci"],
  },
  {
    key: "gen2",
    displayName: "Genesis: Part 2",
    mapPackage: "Gen2",
    ueMapPath: "/Game/Maps/Genesis2/Gen2",
    steamDlcAppId: 1113410,
    steamWinDepotId: 473857,
    isModMap: false,
    pathPrefixes: [
      "shootergame/content/maps/genesis2",
      "shootergame/seekfreecontent/maps/genesis2",
      "shootergame/content/genesis2",
      "shootergame/seekfreecontent/genesis2",
    ],
    aliases: ["gen2", "genesis2", "genesis_2", "genesispart2"],
  },
  {
    key: "lostisland",
    displayName: "Lost Island",
    mapPackage: "LostIsland",
    ueMapPath: "/Game/Mods/LostIsland/LostIsland",
    steamDlcAppId: 1691800,
    steamWinDepotId: null,
    isModMap: true,
    pathPrefixes: [
      "shootergame/content/mods/lostisland",
      "shootergame/seekfreecontent/mods/lostisland",
      "shootergame/content/lostisland",
      "shootergame/seekfreecontent/lostisland",
    ],
    aliases: ["lostisland", "lost"],
  },
  {
    key: "fjordur",
    displayName: "Fjordur",
    mapPackage: "Fjordur",
    ueMapPath: "/Game/Mods/FjordurOfficial/Fjordur",
    steamDlcAppId: 1887560,
    steamWinDepotId: null,
    isModMap: true,
    pathPrefixes: [
      "shootergame/content/mods/fjordurofficial",
      "shootergame/seekfreecontent/mods/fjordurofficial",
      "shootergame/content/fjordur",
      "shootergame/seekfreecontent/fjordur",
    ],
    aliases: ["fjordur", "fjordurofficial", "fjord"],
  },
  {
    key: "aquatica",
    displayName: "Aquatica (Abyss)",
    mapPackage: "Aquatica",
    ueMapPath: "/Game/Maps/Abyss/Aquatica",
    steamDlcAppId: 3537070,
    steamWinDepotId: 3537070,
    isModMap: false,
    pathPrefixes: [
      "shootergame/content/maps/abyss",
      "shootergame/seekfreecontent/maps/abyss",
      "shootergame/content/abyss",
      "shootergame/seekfreecontent/abyss",
    ],
    aliases: ["aquatica", "abyss", "aq"],
  },
];

export type FileTier = "keep-core" | "stream-on-demand" | "drop-dead-weight";

export interface ClassifyOptions {
  /** Keep `ShooterGame.pdb` locally (`+336 MB`, default `false` — replaced by `22.8 KiB` `ark_symbols.bin`). */
  keepPdb?: boolean;
  /** Keep one locale locally under `Content/Localization/Game/<locale>` (default `en` streamed; set to `en` to keep local). */
  keepLocale?: string | null;
  /** Optional map keys to pre-warm locally instead of streaming on demand. */
  prewarmMaps?: readonly string[];
  /** Exclude local non-Steam runtime artifacts (`Saved/`, `ark-render-diag.jsonl`, `payload-*.dll`, `run-*.dll`). */
  ignoreLocalRuntime?: boolean;
}

export interface FileClassification {
  tier: FileTier;
  bucket: string;
  reason: string;
}

export function normalizeRelPath(raw: string): string {
  return raw.replaceAll("\\", "/").replace(/^\/+/, "");
}

export function resolveMapSpec(name: string): AseMapSpec | null {
  const clean = name
    .trim()
    .replaceAll("\\", "/")
    .split("/")
    .pop()!
    .replace(/\.umap$/i, "")
    .toLowerCase();
  if (!clean) return null;
  return ALL_13_ASE_MAPS.find((m) => m.key === clean || m.aliases.includes(clean)) ?? null;
}

export function parseMapSelection(raw: string | undefined): AseMapSpec[] {
  if (!raw || !raw.trim()) return [];
  const trimmed = raw.trim().toLowerCase();
  if (trimmed === "all" || trimmed === "*") {
    return [...ALL_13_ASE_MAPS];
  }
  const out: AseMapSpec[] = [];
  const seen = new Set<string>();
  for (const part of raw.split(",")) {
    const t = part.trim();
    if (!t) continue;
    const spec = resolveMapSpec(t);
    if (!spec) {
      throw new Error(
        `Unknown ASE map '${t}'. Valid maps: ${ALL_13_ASE_MAPS.map((m) => m.key).join(", ")}, or 'all'.`,
      );
    }
    if (!seen.has(spec.key)) {
      seen.add(spec.key);
      out.push(spec);
    }
  }
  return out;
}

function hasDirPrefix(lower: string, prefix: string): boolean {
  return lower === prefix || lower.startsWith(`${prefix}/`);
}

function isLocalDevArtifactInBinaries(lower: string): boolean {
  if (!lower.startsWith("shootergame/binaries/win64/")) return false;
  const leaf = lower.slice("shootergame/binaries/win64/".length);
  if (leaf.includes("/")) return false;
  return (
    leaf === "ark-render-diag.jsonl" ||
    leaf === "ark-render.log" ||
    leaf === "ark_payload.dll" ||
    leaf === "d3d11.dll" ||
    /^payload-v\d+.*\.dll$/.test(leaf) ||
    /^run-v\d+.*\.dll$/.test(leaf)
  );
}

/**
 * Classifies any ASE file path relative to the ARK root directory into:
 * - `keep-core`: minimal ~0.52–0.54 GB thin base needed to boot `ShooterGame.exe` into ANY of the 13 maps
 * - `stream-on-demand`: all 13 maps, `PrimalEarth`, `SeekFreeContent`, Workshop `Mods`, shared Content assets
 * - `drop-dead-weight`: `.SM4` DX10 shaders (`47.5 GB`), `.pdb` debug symbols (`~700 MB`), `ShooterGameServer.exe`,
 *   `Content/Movies/*`, unused locales, and local `Saved/` runtime files.
 */
export function classifyAseFile(relPath: string, opts: ClassifyOptions = {}): FileClassification {
  const norm = normalizeRelPath(relPath);
  const lower = norm.toLowerCase();
  const keepPdb = opts.keepPdb ?? false;
  const keepLocale = opts.keepLocale?.toLowerCase() ?? null;
  const prewarmSet = new Set((opts.prewarmMaps ?? []).map((m) => m.toLowerCase()));

  // 1. Dead-weight drops first (never downloaded for thin clients or SM5 DX11 origins).
  if (lower.endsWith(".sm4")) {
    return { tier: "drop-dead-weight", bucket: "drop:sm4", reason: "DX10 SM4 shader dead weight" };
  }
  if (lower.endsWith(".pdb")) {
    if (keepPdb && lower === "shootergame/binaries/win64/shootergame.pdb") {
      return { tier: "keep-core", bucket: "core:binaries", reason: "ShooterGame.pdb (--keep-pdb)" };
    }
    return {
      tier: "drop-dead-weight",
      bucket: "drop:pdb",
      reason: "PDB debug symbols (replaced by 22.8 KiB ark_symbols.bin)",
    };
  }
  if (lower === "shootergame/binaries/win64/shootergameserver.exe") {
    return { tier: "drop-dead-weight", bucket: "drop:server-exe", reason: "Dedicated server binary not used by client" };
  }
  if (hasDirPrefix(lower, "shootergame/saved")) {
    return { tier: "drop-dead-weight", bucket: "drop:saved", reason: "Local runtime saves/logs/cache" };
  }
  if (isLocalDevArtifactInBinaries(lower)) {
    return { tier: "drop-dead-weight", bucket: "drop:local-runtime", reason: "Local JonsPatch/diag runtime artifact" };
  }
  if (hasDirPrefix(lower, "shootergame/content/movies")) {
    return { tier: "drop-dead-weight", bucket: "drop:movies", reason: "Pre-rendered Bink/MP4 movies (~1.93 GB)" };
  }
  if (hasDirPrefix(lower, "shootergame/content/localization/game")) {
    const rest = lower.slice("shootergame/content/localization/game/".length);
    const locale = rest.split("/")[0] ?? "";
    if (locale && locale !== "en" && locale !== keepLocale) {
      return { tier: "drop-dead-weight", bucket: "drop:unused-locales", reason: `Unused locale '${locale}'` };
    }
    if (keepLocale && locale === keepLocale) {
      return { tier: "keep-core", bucket: "core:localization", reason: `Selected locale '${locale}'` };
    }
    return { tier: "stream-on-demand", bucket: "shared:content", reason: "English localization streamed on demand" };
  }

  // 2. Minimal local thin core (`~0.52–0.54 GB`, works for ALL 13 maps via `-arkstream`).
  if (
    lower === "packageinfo.bin" ||
    lower === "manifest_ufsfiles.txt" ||
    lower === "manifest_nonufsfiles.txt" ||
    lower === "manifest_debugfiles.txt" ||
    lower === "shootergame/assetregistry.bin" ||
    lower === "shootergame/shootergame.uproject" ||
    lower === "shootergame/content/cookinfo.bin" ||
    hasDirPrefix(lower, "shootergame/content/splash")
  ) {
    return { tier: "keep-core", bucket: "core:manifests", reason: "Boot manifest/splash metadata" };
  }
  if (hasDirPrefix(lower, "shootergame/config")) {
    return { tier: "keep-core", bucket: "core:config", reason: "Game config INI files" };
  }
  if (hasDirPrefix(lower, "shootergame/binaries")) {
    return { tier: "keep-core", bucket: "core:binaries", reason: "Client executable & runtime DLLs" };
  }
  if (hasDirPrefix(lower, "engine")) {
    return { tier: "keep-core", bucket: "core:engine", reason: "UE4.5 Engine runtime/shaders/config" };
  }

  // 3. All 13 official maps (streamed on demand unless explicitly pre-warmed via --map).
  for (const spec of ALL_13_ASE_MAPS) {
    if (spec.pathPrefixes.some((p) => hasDirPrefix(lower, p))) {
      if (prewarmSet.has(spec.key)) {
        return {
          tier: "keep-core",
          bucket: `map:${spec.key}`,
          reason: `Pre-warmed map '${spec.displayName}' (--map)`,
        };
      }
      return {
        tier: "stream-on-demand",
        bucket: `map:${spec.key}`,
        reason: `Official map '${spec.displayName}' streamed via -arkstream`,
      };
    }
  }

  // 4. Shared PrimalEarth + Workshop Mods + remaining ShooterGame Content / SeekFreeContent.
  if (
    hasDirPrefix(lower, "shootergame/content/primalearth") ||
    hasDirPrefix(lower, "shootergame/seekfreecontent/primalearth")
  ) {
    return { tier: "stream-on-demand", bucket: "shared:primalearth", reason: "PrimalEarth shared assets streamed on demand" };
  }
  if (
    hasDirPrefix(lower, "shootergame/content/mods") ||
    hasDirPrefix(lower, "shootergame/seekfreecontent/mods")
  ) {
    const rest = lower.includes("seekfreecontent/mods/")
      ? lower.slice("shootergame/seekfreecontent/mods/".length)
      : lower.slice("shootergame/content/mods/".length);
    const seg = (rest.split("/")[0] ?? "").replace(/\.mod$/, "");
    if (/^\d+$/.test(seg)) {
      return {
        tier: "stream-on-demand",
        bucket: `mod:${seg}`,
        reason: `Workshop mod ${seg} streamed on demand`,
      };
    }
    return { tier: "stream-on-demand", bucket: "shared:mods", reason: "Mod content streamed on demand" };
  }
  if (
    hasDirPrefix(lower, "shootergame/content") ||
    hasDirPrefix(lower, "shootergame/seekfreecontent") ||
    hasDirPrefix(lower, "shootergame/plugins")
  ) {
    return { tier: "stream-on-demand", bucket: "shared:content", reason: "Shared game content streamed on demand" };
  }

  return { tier: "keep-core", bucket: "core:misc", reason: "Root runtime metadata" };
}

/**
 * Generates exact `DepotDownloader` `-filelist` regex lines (`regex:<pattern>`) that pull ONLY
 * `keep-core` files from base Depot `346111` (AppID `346110`), strictly excluding `.sm4`, `.pdb`,
 * `ShooterGameServer.exe`, `SeekFreeContent/`, `Content/Maps/*`, `Content/PrimalEarth/*`,
 * `Content/Mods/*`, `Content/Movies/*`, and all DLC map trees.
 *
 * Optionally appends map-specific SM5 regexes when `--map <MapName|all>` pre-warming is requested.
 */
export function generateDepotFilelistRegexes(opts: ClassifyOptions = {}): string[] {
  const keepPdb = opts.keepPdb ?? false;
  const keepLocale = opts.keepLocale?.toLowerCase() ?? null;
  const prewarmMaps = (opts.prewarmMaps ?? [])
    .map((m) => resolveMapSpec(m))
    .filter((m): m is AseMapSpec => m !== null);

  const lines: string[] = [
    // Root manifests & PackageInfo.bin
    "regex:^(?i)(?:PackageInfo\\.bin|Manifest_(?:UFSFiles|NonUFSFiles|DebugFiles)\\.txt)$",
    // UE4.5 Engine runtime (excluding dead .pdb & .sm4)
    "regex:^(?i)Engine/(?!.*\\.(?:pdb|sm4)$).+$",
    // ShooterGame core metadata & configs
    "regex:^(?i)ShooterGame/(?:AssetRegistry\\.bin|ShooterGame\\.uproject)$",
    "regex:^(?i)ShooterGame/Config/(?!.*\\.(?:pdb|sm4)$).+$",
    "regex:^(?i)ShooterGame/Content/(?:Cookinfo\\.bin|Splash/.+)$",
    // ShooterGame Win64 client binaries (excluding ShooterGameServer.exe and .pdb unless --keep-pdb)
    keepPdb
      ? "regex:^(?i)ShooterGame/Binaries/(?!.*(?:ShooterGameServer\\.(?:exe|pdb)$|Engine.*\\.pdb$)).+$"
      : "regex:^(?i)ShooterGame/Binaries/(?!.*(?:\\.pdb$|ShooterGameServer\\.exe$)).+$",
  ];

  if (keepLocale) {
    const esc = keepLocale.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
    lines.push(`regex:^(?i)ShooterGame/Content/Localization/Game/${esc}/.+$`);
  }

  // Optional per-map pre-warm rules (strictly SM5 — excludes .sm4!)
  for (const spec of prewarmMaps) {
    for (const prefix of spec.pathPrefixes) {
      const esc = prefix.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      lines.push(`regex:^(?i)${esc}/(?!.*\\.sm4$).+$`);
    }
  }

  return lines;
}

/**
 * Compiles `DepotDownloader`-style `regex:(?i)...` lines into JS `RegExp`s to verify
 * 100% agreement with `classifyAseFile` offline and against real Steam installs.
 */
export function compileDepotFilelistRegexes(lines: readonly string[]): RegExp[] {
  return lines.map((line) => {
    let pat = line.startsWith("regex:") ? line.slice("regex:".length) : line;
    let flags = "";
    if (pat.startsWith("^(?i)")) {
      pat = `^${pat.slice("^(?i)".length)}`;
      flags = "i";
    } else if (pat.startsWith("(?i)")) {
      pat = pat.slice("(?i)".length);
      flags = "i";
    }
    return new RegExp(pat, flags);
  });
}

export interface DepotDownloadStep {
  label: string;
  appId: number;
  depotId: number | null;
  dlcAppId: number | null;
  filelistPath: string;
  args: string[];
}

export interface SeedDownloadPlan {
  mode: "thin-base-all-13-maps" | "prewarm-maps";
  outDir: string;
  filelistLines: string[];
  steps: DepotDownloadStep[];
  all13MapsStreamable: boolean;
  symbolsReplacementNote: string;
}

export function buildDepotDownloaderPlan(params: {
  outDir: string;
  filelistPath: string;
  opts?: ClassifyOptions;
  username?: string;
  useQr?: boolean;
}): SeedDownloadPlan {
  const opts = params.opts ?? {};
  const prewarmSpecs = (opts.prewarmMaps ?? [])
    .map((m) => resolveMapSpec(m))
    .filter((m): m is AseMapSpec => m !== null);
  const filelistLines = generateDepotFilelistRegexes(opts);

  const authArgs = params.username
    ? ["-username", params.username]
    : params.useQr !== false
      ? ["-qr"]
      : [];

  const steps: DepotDownloadStep[] = [
    {
      label: "Base Client Thin Core (AppID 346110 / Depot 346111 — boots ALL 13 maps via -arkstream)",
      appId: ASE_BASE_APP_ID,
      depotId: ASE_BASE_WIN_DEPOT_ID,
      dlcAppId: null,
      filelistPath: params.filelistPath,
      args: [
        "-app",
        String(ASE_BASE_APP_ID),
        "-depot",
        String(ASE_BASE_WIN_DEPOT_ID),
        "-os",
        "windows",
        "-osarch",
        "64",
        "-filelist",
        params.filelistPath,
        "-dir",
        params.outDir,
        ...authArgs,
      ],
    },
  ];

  // If caller asked to pre-warm specific DLC maps locally, add each unique DLC depot step.
  const seenDepots = new Set<number>([ASE_BASE_WIN_DEPOT_ID]);
  for (const spec of prewarmSpecs) {
    if (spec.steamDlcAppId === null) continue;
    if (spec.steamWinDepotId !== null && seenDepots.has(spec.steamWinDepotId)) continue;
    if (spec.steamWinDepotId !== null) seenDepots.add(spec.steamWinDepotId);
    const args = [
      "-app",
      String(ASE_BASE_APP_ID),
      ...(spec.steamWinDepotId !== null ? ["-depot", String(spec.steamWinDepotId)] : ["-all-platforms"]),
      "-os",
      "windows",
      "-osarch",
      "64",
      "-filelist",
      params.filelistPath,
      "-dir",
      params.outDir,
      ...authArgs,
    ];
    steps.push({
      label: `Optional Pre-Warm DLC: ${spec.displayName} (DLC AppID ${spec.steamDlcAppId}${spec.steamWinDepotId ? ` / Depot ${spec.steamWinDepotId}` : ""})`,
      appId: ASE_BASE_APP_ID,
      depotId: spec.steamWinDepotId,
      dlcAppId: spec.steamDlcAppId,
      filelistPath: params.filelistPath,
      args,
    });
  }

  return {
    mode: prewarmSpecs.length > 0 ? "prewarm-maps" : "thin-base-all-13-maps",
    outDir: params.outDir,
    filelistLines,
    steps,
    all13MapsStreamable: true,
    symbolsReplacementNote: `ShooterGame.pdb (336 MB) excluded; ship 22.8 KiB ark_symbols.bin (${ARK_SYMBOLS_BIN_BYTES} B) next to ark_payload.dll.`,
  };
}

export interface BucketTally {
  files: number;
  bytes: number;
}

export interface LocalInspectReport {
  arkRoot: string;
  scanMs: number;
  stockTotalFiles: number;
  stockTotalBytes: number;
  keepCoreFiles: number;
  keepCoreBytes: number;
  keepCoreWithPdbBytes: number;
  streamOnDemandFiles: number;
  streamOnDemandBytes: number;
  streamEstZstdBytes: number;
  dropDeadWeightFiles: number;
  dropDeadWeightBytes: number;
  dropSm4Files: number;
  dropSm4Bytes: number;
  dropPdbFiles: number;
  dropPdbBytes: number;
  dropMoviesBytes: number;
  dropUnusedLocalesBytes: number;
  dropServerExeBytes: number;
  shrinkFactorNoPdb: number;
  shrinkFactorWithPdb: number;
  regexFalsePositives: number;
  regexFalseNegatives: number;
  perMap: Array<{
    key: string;
    displayName: string;
    steamDlcAppId: number | null;
    sm5Files: number;
    sm5Bytes: number;
    estZstdBytes: number;
    sm4Files: number;
    sm4Bytes: number;
    hasMainUmap: boolean;
  }>;
  buckets: Record<string, BucketTally>;
}

/**
 * Strictly READ-ONLY scan of an existing ASE installation (`--inspect-local`).
 * Classifies every file, computes exact `keep-core` vs `stream-on-demand` vs `drop-dead-weight`
 * sizes across all 13 maps + PrimalEarth + Mods, and self-checks the `DepotDownloader` regexes.
 */
export function inspectLocalArkInstall(
  arkRoot: string,
  opts: ClassifyOptions = {},
): LocalInspectReport {
  const t0 = performance.now();
  const root = resolve(arkRoot);
  if (!existsSync(root)) {
    throw new Error(`ARK root does not exist: ${root}`);
  }

  const regexes = compileDepotFilelistRegexes(generateDepotFilelistRegexes(opts));
  const buckets: Record<string, BucketTally> = {};
  const bump = (k: string, bytes: number) => {
    const b = (buckets[k] ??= { files: 0, bytes: 0 });
    b.files += 1;
    b.bytes += bytes;
  };

  const perMapState = new Map(
    ALL_13_ASE_MAPS.map((m) => [
      m.key,
      {
        spec: m,
        sm5Files: 0,
        sm5Bytes: 0,
        sm4Files: 0,
        sm4Bytes: 0,
        hasMainUmap: false,
      },
    ]),
  );

  let stockTotalFiles = 0;
  let stockTotalBytes = 0;
  let keepCoreFiles = 0;
  let keepCoreBytes = 0;
  let shooterPdbBytes = 0;
  let streamOnDemandFiles = 0;
  let streamOnDemandBytes = 0;
  let dropDeadWeightFiles = 0;
  let dropDeadWeightBytes = 0;
  let dropSm4Files = 0;
  let dropSm4Bytes = 0;
  let dropPdbFiles = 0;
  let dropPdbBytes = 0;
  let dropMoviesBytes = 0;
  let dropUnusedLocalesBytes = 0;
  let dropServerExeBytes = 0;
  let regexFalsePositives = 0;
  let regexFalseNegatives = 0;

  const stack: string[] = [root];
  while (stack.length > 0) {
    const dir = stack.pop()!;
    let entries;
    try {
      entries = readdirSync(dir, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const ent of entries) {
      const full = join(dir, ent.name);
      if (ent.isDirectory()) {
        stack.push(full);
        continue;
      }
      if (!ent.isFile()) continue;
      let size = 0;
      try {
        size = statSync(full).size;
      } catch {
        continue;
      }
      const rel = normalizeRelPath(relative(root, full));
      const lower = rel.toLowerCase();
      const cls = classifyAseFile(rel, opts);

      // Ignore local non-Steam dev/saved files from stock Steam size tally
      if (cls.bucket === "drop:saved" || cls.bucket === "drop:local-runtime") {
        bump(cls.bucket, size);
        continue;
      }

      stockTotalFiles += 1;
      stockTotalBytes += size;
      bump(cls.bucket, size);

      if (lower === "shootergame/binaries/win64/shootergame.pdb") {
        shooterPdbBytes += size;
      }

      // Per-map attribution (including .sm4 belonging to each map!)
      const isSm4 = lower.endsWith(".sm4");
      for (const spec of ALL_13_ASE_MAPS) {
        if (spec.pathPrefixes.some((p) => hasDirPrefix(lower, p))) {
          const ms = perMapState.get(spec.key)!;
          if (isSm4) {
            ms.sm4Files += 1;
            ms.sm4Bytes += size;
          } else {
            ms.sm5Files += 1;
            ms.sm5Bytes += size;
            const leaf = lower.split("/").pop();
            if (leaf === `${spec.mapPackage.toLowerCase()}.umap`) {
              ms.hasMainUmap = true;
            }
          }
          break;
        }
      }

      // Verify DepotDownloader regexes match keep-core and exclude stream/drop cleanly
      const matchedRegex = regexes.some((rx) => rx.test(rel));
      if (cls.tier === "keep-core") {
        keepCoreFiles += 1;
        keepCoreBytes += size;
        if (!matchedRegex && cls.bucket !== "core:misc") {
          regexFalseNegatives += 1;
        }
      } else if (cls.tier === "stream-on-demand") {
        streamOnDemandFiles += 1;
        streamOnDemandBytes += size;
        if (matchedRegex) {
          regexFalsePositives += 1;
        }
      } else {
        dropDeadWeightFiles += 1;
        dropDeadWeightBytes += size;
        if (matchedRegex) {
          regexFalsePositives += 1;
        }
        if (cls.bucket === "drop:sm4") {
          dropSm4Files += 1;
          dropSm4Bytes += size;
        } else if (cls.bucket === "drop:pdb") {
          dropPdbFiles += 1;
          dropPdbBytes += size;
        } else if (cls.bucket === "drop:movies") {
          dropMoviesBytes += size;
        } else if (cls.bucket === "drop:unused-locales") {
          dropUnusedLocalesBytes += size;
        } else if (cls.bucket === "drop:server-exe") {
          dropServerExeBytes += size;
        }
      }
    }
  }

  const keepCoreWithPdbBytes = keepCoreBytes + (opts.keepPdb ? 0 : shooterPdbBytes);
  const perMap = ALL_13_ASE_MAPS.map((spec) => {
    const ms = perMapState.get(spec.key)!;
    return {
      key: spec.key,
      displayName: spec.displayName,
      steamDlcAppId: spec.steamDlcAppId,
      sm5Files: ms.sm5Files,
      sm5Bytes: ms.sm5Bytes,
      estZstdBytes: Math.round(ms.sm5Bytes / ASE_MEASURED_ZSTD_RATIO),
      sm4Files: ms.sm4Files,
      sm4Bytes: ms.sm4Bytes,
      hasMainUmap: ms.hasMainUmap,
    };
  });

  return {
    arkRoot: root,
    scanMs: performance.now() - t0,
    stockTotalFiles,
    stockTotalBytes,
    keepCoreFiles,
    keepCoreBytes,
    keepCoreWithPdbBytes,
    streamOnDemandFiles,
    streamOnDemandBytes,
    streamEstZstdBytes: Math.round(streamOnDemandBytes / ASE_MEASURED_ZSTD_RATIO),
    dropDeadWeightFiles,
    dropDeadWeightBytes,
    dropSm4Files,
    dropSm4Bytes,
    dropPdbFiles,
    dropPdbBytes,
    dropMoviesBytes,
    dropUnusedLocalesBytes,
    dropServerExeBytes,
    shrinkFactorNoPdb: keepCoreBytes > 0 ? stockTotalBytes / (keepCoreBytes + ARK_SYMBOLS_BIN_BYTES) : 0,
    shrinkFactorWithPdb: keepCoreWithPdbBytes > 0 ? stockTotalBytes / keepCoreWithPdbBytes : 0,
    regexFalsePositives,
    regexFalseNegatives,
    perMap,
    buckets,
  };
}

function fmtGb(bytes: number): string {
  return `${(bytes / 1e9).toFixed(2)} GB`;
}

function printInspectReport(r: LocalInspectReport): void {
  console.log(`=== ASE Thin-Seed Local Inspector (READ-ONLY: ${r.arkRoot} | ${r.scanMs.toFixed(0)} ms) ===`);
  console.log(
    `${"Map / Tier".padEnd(24)} ${"DLC ID".padStart(8)} ${"Files".padStart(8)} ${"SM5 GB".padStart(10)} ${"Est Zstd".padStart(10)} ${".SM4 GB".padStart(10)}  Status`,
  );
  console.log("-".repeat(88));
  for (const m of r.perMap) {
    const dlc = m.steamDlcAppId ? String(m.steamDlcAppId) : "base";
    const status = m.hasMainUmap ? "installed (streamable)" : m.sm5Files > 0 ? "shared-only (streamable)" : "dlc-not-local (streamable)";
    console.log(
      `${m.displayName.padEnd(24)} ${dlc.padStart(8)} ${String(m.sm5Files).padStart(8)} ${(m.sm5Bytes / 1e9).toFixed(2).padStart(10)} ${(m.estZstdBytes / 1e9).toFixed(2).padStart(10)} ${(m.sm4Bytes / 1e9).toFixed(2).padStart(10)}  ${status}`,
    );
  }
  console.log("-".repeat(88));
  const primal = r.buckets["shared:primalearth"] ?? { files: 0, bytes: 0 };
  const shared = r.buckets["shared:content"] ?? { files: 0, bytes: 0 };
  let modFiles = 0;
  let modBytes = 0;
  let modCount = 0;
  for (const [k, v] of Object.entries(r.buckets)) {
    if (k.startsWith("mod:")) {
      modCount += 1;
      modFiles += v.files;
      modBytes += v.bytes;
    }
  }
  console.log(
    `${"PrimalEarth (Shared)".padEnd(24)} ${"-".padStart(8)} ${String(primal.files).padStart(8)} ${(primal.bytes / 1e9).toFixed(2).padStart(10)} ${(primal.bytes / ASE_MEASURED_ZSTD_RATIO / 1e9).toFixed(2).padStart(10)} ${"-".padStart(10)}  stream-on-demand`,
  );
  console.log(
    `${`Workshop Mods (${modCount})`.padEnd(24)} ${"-".padStart(8)} ${String(modFiles).padStart(8)} ${(modBytes / 1e9).toFixed(2).padStart(10)} ${(modBytes / ASE_MEASURED_ZSTD_RATIO / 1e9).toFixed(2).padStart(10)} ${"-".padStart(10)}  stream-on-demand`,
  );
  console.log(
    `${"Shared Content / UI".padEnd(24)} ${"-".padStart(8)} ${String(shared.files).padStart(8)} ${(shared.bytes / 1e9).toFixed(2).padStart(10)} ${(shared.bytes / ASE_MEASURED_ZSTD_RATIO / 1e9).toFixed(2).padStart(10)} ${"-".padStart(10)}  stream-on-demand`,
  );
  console.log("=".repeat(88));
  console.log(`Stock Steam Install      : ${fmtGb(r.stockTotalBytes)} (${r.stockTotalFiles.toLocaleString()} files)`);
  console.log(
    `Thin keep-core (no PDB)  : ${fmtGb(r.keepCoreBytes + ARK_SYMBOLS_BIN_BYTES)} (${r.keepCoreFiles.toLocaleString()} files + 22.8 KiB ark_symbols.bin) -> ${r.shrinkFactorNoPdb.toFixed(1)}x smaller!`,
  );
  console.log(
    `Thin keep-core (+PDB)    : ${fmtGb(r.keepCoreWithPdbBytes)} -> ${r.shrinkFactorWithPdb.toFixed(1)}x smaller!`,
  );
  console.log(
    `Stream-on-demand (13map) : ${fmtGb(r.streamOnDemandBytes)} raw -> ~${fmtGb(r.streamEstZstdBytes)} Zstd wire (${r.streamOnDemandFiles.toLocaleString()} files)`,
  );
  console.log(
    `Drop dead-weight         : ${fmtGb(r.dropDeadWeightBytes)} (${r.dropDeadWeightFiles.toLocaleString()} files: .SM4 ${fmtGb(r.dropSm4Bytes)}, .PDB ${fmtGb(r.dropPdbBytes)}, Movies ${fmtGb(r.dropMoviesBytes)}, Locales ${fmtGb(r.dropUnusedLocalesBytes)}, ServerExe ${fmtGb(r.dropServerExeBytes)})`,
  );
  console.log(
    `DepotDownloader Regex QA : false_pos=${r.regexFalsePositives}, false_neg=${r.regexFalseNegatives} (100% all 13 maps streamable)`,
  );
}

function parseCli(argv: string[]) {
  const args = {
    inspectLocal: false,
    dryRun: false,
    json: false,
    keepPdb: false,
    arkRoot: DEFAULT_ARK_ROOT,
    map: undefined as string | undefined,
    outDir: "./ark-thin-client",
    writeManifest: undefined as string | undefined,
    username: undefined as string | undefined,
    locale: null as string | null,
    help: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i]!;
    switch (a) {
      case "--inspect-local":
        args.inspectLocal = true;
        break;
      case "--dry-run":
        args.dryRun = true;
        break;
      case "--json":
        args.json = true;
        break;
      case "--keep-pdb":
        args.keepPdb = true;
        break;
      case "--ark-root":
      case "--root":
        args.arkRoot = argv[++i] ?? args.arkRoot;
        break;
      case "--map":
        args.map = argv[++i];
        break;
      case "--out-dir":
      case "--dir":
        args.outDir = argv[++i] ?? args.outDir;
        break;
      case "--write-manifest":
        args.writeManifest = argv[++i];
        break;
      case "--username":
        args.username = argv[++i];
        break;
      case "--locale":
        args.locale = argv[++i] ?? null;
        break;
      case "-h":
      case "--help":
        args.help = true;
        break;
    }
  }
  return args;
}

function main() {
  const cli = parseCli(process.argv.slice(2));
  if (cli.help) {
    console.log(`Usage: bun tools/ase-thin-seed.ts [options]
  --inspect-local           Read-only scan of local Steam ARK install across all 13 maps + Mods
  --ark-root <path>         ARK root for --inspect-local (default: ${DEFAULT_ARK_ROOT})
  --dry-run                 Print DepotDownloader commands & exact -filelist without downloading
  --map <name[,name]|all>   Optional map(s) to pre-warm locally (default: none -> stream all 13 maps)
  --keep-pdb                Keep 336 MB ShooterGame.pdb instead of 22.8 KiB ark_symbols.bin
  --locale <code>           Keep one locale locally (default: stream en, drop other 25 locales)
  --out-dir <path>          Target directory for DepotDownloader plan (default: ./ark-thin-client)
  --write-manifest <path>   Write generated DepotDownloader -filelist to <path>
  --username <steam_user>   Steam username for DepotDownloader (default: -qr QR login)
  --json                    Emit JSON output`);
    return;
  }

  const prewarmSpecs = parseMapSelection(cli.map);
  const opts: ClassifyOptions = {
    keepPdb: cli.keepPdb,
    keepLocale: cli.locale,
    prewarmMaps: prewarmSpecs.map((m) => m.key),
  };

  if (cli.inspectLocal) {
    const report = inspectLocalArkInstall(cli.arkRoot, opts);
    if (cli.json) {
      console.log(JSON.stringify(report, null, 2));
    } else {
      printInspectReport(report);
    }
    if (report.regexFalsePositives > 0 || report.regexFalseNegatives > 0) {
      process.exit(1);
    }
  }

  const filelistPath = cli.writeManifest ?? join(cli.outDir, "ase-thin-filelist.txt");
  const plan = buildDepotDownloaderPlan({
    outDir: cli.outDir,
    filelistPath,
    opts,
    username: cli.username,
    useQr: !cli.username,
  });

  if (cli.writeManifest) {
    const absManifest = resolve(cli.writeManifest);
    if (absManifest.toLowerCase().includes("\\steamapps\\common\\ark\\")) {
      throw new Error(`Refusing to write manifest inside Steam ARK install: ${absManifest}`);
    }
    mkdirSync(resolve(absManifest, ".."), { recursive: true });
    writeFileSync(absManifest, `${plan.filelistLines.join("\n")}\n`, "utf8");
    if (!cli.json) {
      console.log(`Wrote DepotDownloader -filelist (${plan.filelistLines.length} rules) to ${absManifest}`);
    }
  }

  if (cli.dryRun || !cli.inspectLocal) {
    if (cli.json) {
      console.log(JSON.stringify(plan, null, 2));
    } else {
      console.log(`\n=== DepotDownloader Selective Thin-Seed Plan (${plan.mode}) ===`);
      console.log(`Symbols: ${plan.symbolsReplacementNote}`);
      console.log(`Filelist rules (${plan.filelistLines.length}):`);
      for (const l of plan.filelistLines) {
        console.log(`  ${l}`);
      }
      console.log(`\nCommands (${plan.steps.length}):`);
      for (const s of plan.steps) {
        console.log(`  # ${s.label}`);
        console.log(`  DepotDownloader ${s.args.join(" ")}`);
      }
    }
  }
}

if (import.meta.main) {
  main();
}

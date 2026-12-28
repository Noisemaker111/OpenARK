#!/usr/bin/env bun
// ARK: Survival Evolved mod suite: create (`new`), build cooked data-only .uasset/.mod (`build`), live warm-server test (`test`), auto-retest on save (`watch`), Dev Kit cook (`cook`), and inspect (`inspect`).
/**
 * Complete ARK mod creation, packaging, and warm-server test loop CLI.
 *
 *   bun tools/mod/mod.ts new <dir> --id <id> --name "<Name>" [--folder <Folder>]
 *   bun tools/mod/mod.ts build <dir>
 *   bun tools/mod/mod.ts test <dir-or-id> [test.ts options...]
 *   bun tools/mod/mod.ts watch <dir> [--testmap modtest]
 *   bun tools/mod/mod.ts cook <dir>            (uses ARK Dev Kit UE4Editor-Cmd.exe if installed)
 *   bun tools/mod/mod.ts inspect <file>        (inspect .uasset or .mod binary)
 */
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, rmSync, watch, writeFileSync, readdirSync } from "node:fs";
import { basename, join, resolve } from "node:path";
import { decodePngRgbaCore } from "../../../tools/kit/parity-png";
import { CRAFTING_STATIONS } from "./stations";
import {
  buildBlueprintUasset,
  buildDotMod,
  buildIconUasset,
  buildModInfo,
  buildModMeta,
  guidHexUpper,
  parseAssetRef,
  parseUasset,
  type PropValue,
} from "./uasset";
import { ModTestSession, parseTestArgs, runOnce } from "./test";

export interface ModAssetManifest {
  /** Asset file name without `.uasset`, e.g. `PrimalItem_SuperSpyglass` (relative subpath allowed, e.g. `Items/SuperSpyglass`). */
  name: string;
  /** Parent class ref, e.g. `/Game/PrimalEarth/CoreBlueprints/Items/Tools/PrimalItem_WeaponSpyglass.PrimalItem_WeaponSpyglass_C` or `/Script/ShooterGame.PrimalEngramEntry`. */
  parent: string;
  /** CDO property overrides (`Default__<Name>_C`). */
  properties: Record<string, PropValue>;
  /** Optional `ClassConfigName` (default `"Game"`). */
  classConfigName?: string;
}

export interface ModManifest {
  /** Numeric mod ID (Workshop ID or local dev ID like 999000001). */
  id: string;
  /** Human-readable mod name written into `UPrimalGameData.ModName`. */
  name: string;
  /** Short description written into `UPrimalGameData.ModDescription`. */
  description?: string;
  /** Folder name under `/Game/Mods/<folder>/` (defaults to sanitized `name`). */
  folder?: string;
  /** PrimalGameData asset name (defaults to `PrimalGameData_BP_<folder>`). */
  primalGameDataName?: string;
  /** Extra CDO overrides on `PrimalGameData_BP_<folder>` (e.g. `GlobalGeneralArmorRatingMultiplier`, `AdditionalEngramBlueprintClasses`, `Remap_Items`, `Remap_NPC`, `Remap_NPCSpawnEntries`). */
  gameDataProperties?: Record<string, PropValue>;
  /** Additional cooked data-only Blueprint assets (items, engrams, dino variants, spawn tables). */
  assets?: ModAssetManifest[];
  /** Packages another step cooked straight into `dist/` (the Dino Books' `art/`); a build keeps them. A trailing `*` keeps a family. */
  prebuilt?: string[];
  /** Map from package name to its mod-relative RGBA PNG. */
  icons?: Record<string, string>;
  /** Item package names intentionally distributed without any recipe, e.g. loot-only rewards. */
  nonCraftableItems?: string[];
  /** Auto-wire listed engram asset names into `PrimalGameData.AdditionalEngramBlueprintClasses`. */
  engrams?: string[];
  /** Auto-wire item/dino/spawn remaps into `PrimalGameData.Remap_Items`, `Remap_NPC`, `Remap_NPCSpawnEntries`. */
  remaps?: {
    items?: Array<{ from: string; to: string }>;
    npcs?: Array<{ from: string; to: string }>;
    spawns?: Array<{ from: string; to: string }>;
    engrams?: Array<{ from: string; to: string }>;
  };
  /** The crate this mod's actions run in, from the repo root: a build is refused while the mod check finds something in it. */
  code?: string;
  /** The mod's code in Blood, a package that our own server and client load (docs/blood-mods.md). */
  library?: string;
  /** Editor-only source folder (meshes/textures/materials/graphs) cooked via `mod.ts cook` when ARK Dev Kit is installed. */
  devKitModDir?: string;
  /** Automated checks run by `bun tools/mod/mod.ts test <dir>`. */
  tests?: {
    reload_packages?: string[];
    inspect?: Array<{ class: string; props?: string[] }>;
    spawn?: Array<{ class: string; props?: string[] }>;
    census?: string[];
    exec?: string[];
    expect?: string[];
    client_items?: string[];
  };
}

function usage(): never {
  console.log(`Usage (canonical: \`openark mod pack ...\`):
  bun tools/mod/mod.ts new <dir> --id <num> --name "<Name>" [--folder <Folder>] [--description "<Desc>"]
  bun tools/mod/mod.ts build <dir>
  bun tools/mod/mod.ts test <dir-or-id> [test.ts options...]
  bun tools/mod/mod.ts watch <dir> [--testmap modtest]
  bun tools/mod/mod.ts cook <dir>
  bun tools/mod/mod.ts inspect <file.uasset|file.mod>`);
  process.exit(1);
}

function sanitizeFolder(name: string): string {
  return name.replace(/[^A-Za-z0-9_]/g, "") || "CustomMod";
}

function resolveModAssetRef(folder: string, refStr: string) {
  if (refStr.startsWith("/")) return parseAssetRef(refStr);
  const short = refStr.split("/").pop() || refStr;
  return parseAssetRef(`/Game/Mods/${folder}/${refStr}.${short}_C`);
}

/**
 * What stock sets alongside an item's `CraftingRequiresInventoryComponent`, filled in so no mod writes it:
 * its engram does not put the blueprint in the player's own inventory (the native default is true), and
 * each required station's structures list it in `AdditionalStructureEngrams`.
 */
function wireStations(folder: string, assets: ModAssetManifest[]) {
  const itemRef = (asset: ModAssetManifest) => resolveModAssetRef(folder, asset.name);
  const stationItems = new Map<string, ReturnType<typeof parseAssetRef>[]>();
  const stationOnly = new Set<string>();
  for (const asset of assets) {
    const required = asset.properties.CraftingRequiresInventoryComponent;
    if (required?.type !== "object_array" || required.refs.length === 0) continue;
    stationOnly.add(itemRef(asset).packagePath.toLowerCase());
    for (const inventory of required.refs) {
      const station = CRAFTING_STATIONS.find((s) => parseAssetRef(s.inventory).packagePath === inventory.packagePath);
      for (const structure of station?.structures ?? []) {
        stationItems.set(structure, [...(stationItems.get(structure) ?? []), itemRef(asset)]);
      }
    }
  }
  return {
    engramDefaults(properties: Record<string, PropValue>): Record<string, PropValue> {
      const entry = properties.BluePrintEntry;
      if (entry?.type !== "object" || !stationOnly.has(entry.ref.packagePath.toLowerCase())) return properties;
      return { bGiveBlueprintToPlayerInventory: { type: "bool", value: false }, ...properties };
    },
    rows: [...stationItems].map(([structure, additions]) => ({ forClass: parseAssetRef(structure), additions })),
  };
}

/** Refuses a mod whose own code loses, changes or copies something it does not say (docs/mod-check.md). */
function checkWhatItDoes(dir: string): void {
  const { code, name } = JSON.parse(readFileSync(join(resolve(dir), "mod.json"), "utf8").replace(/^\uFEFF/, "")) as ModManifest;
  if (!code) return;
  const root = resolve(import.meta.dir, "../../..");
  if (!existsSync(join(root, code, "actions.json"))) throw new Error(`${name} runs ${code}, which has no actions.json: write down what it can be asked to do`);
  if (spawnSync("bash", [join(root, "tools/mod-check.sh")], { stdio: "inherit" }).status !== 0) {
    console.error(`${name} was not packed.`);
    process.exit(1);
  }
}

export function buildMod(dirPath: string): { id: string; folder: string; distDir: string; files: string[]; ms: number } {
  const t0 = performance.now();
  const dir = resolve(dirPath);
  const manifestPath = join(dir, "mod.json");
  if (!existsSync(manifestPath)) {
    throw new Error(`no mod.json found in ${dir}`);
  }
  const m = JSON.parse(readFileSync(manifestPath, "utf8").replace(/^\uFEFF/, "")) as ModManifest;
  if (!/^\d+$/.test(String(m.id))) throw new Error(`invalid numeric mod id '${m.id}'`);

  const id = String(m.id);
  const folder = m.folder ? sanitizeFolder(m.folder) : sanitizeFolder(m.name);
  const pgdName = m.primalGameDataName || `PrimalGameData_BP_${folder}`;
  const distDir = join(dir, "dist");
  const modDir = join(distDir, id);
  const prebuilt = (m.prebuilt ?? []).flatMap((entry) => {
    const names = entry.endsWith("*")
      ? readdirSync(modDir).filter((f) => f.startsWith(entry.slice(0, -1)) && f.endsWith(".uasset")).map((f) => f.slice(0, -".uasset".length)).sort()
      : [entry];
    if (!names.length) throw new Error(`prebuilt '${entry}' matches nothing in ${modDir}`);
    return names.map((name) => ({ name, bytes: readFileSync(join(modDir, `${name}.uasset`)) }));
  });
  rmSync(modDir, { recursive: true, force: true });
  mkdirSync(modDir, { recursive: true });

  const written: string[] = [];
  for (const { name, bytes } of prebuilt) {
    writeFileSync(join(modDir, `${name}.uasset`), bytes);
    written.push(`${id}/${name}.uasset (${bytes.length} B)`);
  }
  for (const [name, source] of Object.entries(m.icons ?? {})) {
    if (!/^[A-Za-z0-9_]+$/.test(name)) throw new Error(`invalid icon package name '${name}'`);
    const icon = decodePngRgbaCore(readFileSync(join(dir, source)));
    const uasset = buildIconUasset(`/Game/Mods/${folder}/${name}`, icon);
    writeFileSync(join(modDir, `${name}.uasset`), uasset);
    written.push(`${id}/${name}.uasset (${uasset.length} B)`);
  }

  const stations = wireStations(folder, m.assets ?? []);

  // 1. Build every custom Blueprint asset (items, engrams, dinos, spawn tables).
  for (const asset of m.assets ?? []) {
    const cleanRel = asset.name.replace(/\\/g, "/").replace(/^\/+|\/+$/g, "");
    const shortName = cleanRel.split("/").pop()!;
    const pkgPath = `/Game/Mods/${folder}/${cleanRel}`;
    const resolvedProps: Record<string, PropValue> = {};
    for (const [k, v] of Object.entries(asset.properties)) {
      if (v.type === "object") {
        const parsed = resolveModAssetRef(folder, `${v.ref.packagePath}${v.ref.objectName ? "." + v.ref.objectName : ""}`);
        resolvedProps[k] = {
          type: "object",
          ref: {
            ...parsed,
            ...(v.ref.classPackage ? { classPackage: v.ref.classPackage } : {}),
            ...(v.ref.className ? { className: v.ref.className } : {}),
          },
        };
      } else {
        resolvedProps[k] = v;
      }
    }
    const uasset = buildBlueprintUasset({
      packagePath: pkgPath,
      assetName: shortName,
      parent: parseAssetRef(asset.parent),
      classConfigName: asset.classConfigName ?? "Game",
      properties: stations.engramDefaults(resolvedProps),
    });
    const outPath = join(modDir, `${cleanRel}.uasset`);
    mkdirSync(resolve(outPath, ".."), { recursive: true });
    writeFileSync(outPath, uasset);
    written.push(`${id}/${cleanRel}.uasset (${uasset.length} B)`);
  }

  // 2. Build PrimalGameData_BP_<folder>.uasset.
  const pgdProps: Record<string, PropValue> = {
    ModName: { type: "str", value: m.name },
    ModDescription: { type: "str", value: m.description ?? `${m.name} (built by ark-render mod suite)` },
    ...(m.gameDataProperties ?? {}),
  };
  if (m.engrams && m.engrams.length > 0 && !pgdProps.AdditionalEngramBlueprintClasses) {
    pgdProps.AdditionalEngramBlueprintClasses = {
      type: "object_array",
      refs: m.engrams.map((e) => resolveModAssetRef(folder, e)),
    };
  }
  if (stations.rows.length > 0) {
    const own = pgdProps.AdditionalStructureEngrams;
    pgdProps.AdditionalStructureEngrams = {
      type: "class_additions",
      entries: [...(own?.type === "class_additions" ? own.entries : []), ...stations.rows],
    };
  }
  const addRemaps = (field: string, list?: Array<{ from: string; to: string }>) => {
    if (list && list.length > 0 && !pgdProps[field]) {
      pgdProps[field] = {
        type: "remap_array",
        entries: list.map((r) => ({ from: resolveModAssetRef(folder, r.from), to: resolveModAssetRef(folder, r.to) })),
      };
    }
  };
  addRemaps("Remap_Items", m.remaps?.items);
  addRemaps("Remap_NPC", m.remaps?.npcs);
  addRemaps("Remap_NPCSpawnEntries", m.remaps?.spawns);
  addRemaps("Remap_Engrams", m.remaps?.engrams);

  const pgdPkgPath = `/Game/Mods/${folder}/${pgdName}`;
  const pgdBuf = buildBlueprintUasset({
    packagePath: pgdPkgPath,
    assetName: pgdName,
    parent: parseAssetRef("/Game/PrimalEarth/CoreBlueprints/PrimalGameData_BP.PrimalGameData_BP_C"),
    properties: pgdProps,
  });
  writeFileSync(join(modDir, `${pgdName}.uasset`), pgdBuf);
  written.push(`${id}/${pgdName}.uasset (${pgdBuf.length} B)`);

  // 3. Write mod.info, modmeta.info, and <id>.mod.
  const guidHex = guidHexUpper(`arkmod:${id}:${folder}`);
  const modInfo = buildModInfo(folder, [folder], id === "999000095" ? 0n : BigInt(Date.now()));
  const modMeta = buildModMeta({ primalGameDataPath: pgdPkgPath, guidHex });
  const dotMod = buildDotMod(BigInt(id), [folder], modMeta);

  writeFileSync(join(modDir, "mod.info"), modInfo);
  writeFileSync(join(modDir, "modmeta.info"), modMeta);
  writeFileSync(join(distDir, `${id}.mod`), dotMod);
  written.push(`${id}/mod.info (${modInfo.length} B)`);
  written.push(`${id}/modmeta.info (${modMeta.length} B)`);
  written.push(`${id}.mod (${dotMod.length} B)`);

  const ms = Math.round((performance.now() - t0) * 10) / 10;
  return { id, folder, distDir, files: written, ms };
}

function cmdNew(args: string[]) {
  const dir = args[0];
  if (!dir) usage();
  // 123456789 (0x75bcd15) is Wildcard's built-in local dev mod ID in FSteamWorkshop::LoadInstalledMods
  // that bypasses Steam Workshop UGC_GetItemInstallInfo on both server and client.
  let id = "123456789";
  let name = basename(resolve(dir));
  let folder = "";
  let description = "";
  for (let i = 1; i < args.length; i++) {
    if (args[i] === "--id" && i + 1 < args.length) id = args[++i];
    else if (args[i] === "--name" && i + 1 < args.length) name = args[++i];
    else if (args[i] === "--folder" && i + 1 < args.length) folder = args[++i];
    else if (args[i] === "--description" && i + 1 < args.length) description = args[++i];
  }
  folder = folder ? sanitizeFolder(folder) : sanitizeFolder(name);
  const fullDir = resolve(dir);
  mkdirSync(fullDir, { recursive: true });

  const itemName = `PrimalItem_${folder}Torch`;
  const engramName = `EngramEntry_${folder}Torch`;

  const manifest: ModManifest = {
    id,
    name,
    description: description || `${name}: data-only ARK mod created with tools/mod`,
    folder,
    engrams: [engramName],
    remaps: {
      items: [
        {
          from: "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponTorch.PrimalItem_WeaponTorch_C",
          to: itemName,
        },
      ],
    },
    assets: [
      {
        name: itemName,
        parent: "/Game/PrimalEarth/CoreBlueprints/Weapons/PrimalItem_WeaponTorch.PrimalItem_WeaponTorch_C",
        properties: {
          DescriptiveNameBase: { type: "str", value: `${name} Feather Torch` },
          ItemDescription: { type: "str", value: "Ultra-light torch built without the ARK Dev Kit." },
          BaseItemWeight: { type: "float", value: 0.1 },
          MaxItemQuantity: { type: "int", value: 10 },
        },
      },
      {
        name: engramName,
        parent: "/Script/ShooterGame.PrimalEngramEntry",
        properties: {
          BluePrintEntry: {
            type: "object",
            ref: { packagePath: `/Game/Mods/${folder}/${itemName}`, objectName: `${itemName}_C` },
          },
          RequiredCharacterLevel: { type: "int", value: 1 },
          RequiredEngramPoints: { type: "int", value: 0 },
        },
      },
    ],
    tests: {
      inspect: [
        { class: `/Game/Mods/${folder}/${itemName}.${itemName}_C`, props: ["DescriptiveNameBase", "BaseItemWeight", "MaxItemQuantity"] },
        { class: `/Game/Mods/${folder}/${engramName}.${engramName}_C`, props: ["RequiredCharacterLevel", "RequiredEngramPoints", "BluePrintEntry"] },
      ],
      spawn: [
        { class: "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP.Dodo_Character_BP_C", props: ["DescriptiveName", "bIsCarnivore", "TargetingTeam"] },
      ],
      census: ["Dodo"],
      expect: [name, "Feather Torch", "BaseItemWeight=0.1000", "MaxItemQuantity=10"],
    },
  };

  writeFileSync(join(fullDir, "mod.json"), `${JSON.stringify(manifest, null, 2)}\n`);
  console.log(`Created mod scaffold at ${fullDir}`);
  console.log(`  Next: bun tools/mod/mod.ts build ${dir}`);
  console.log(`  Test: bun tools/mod/mod.ts test ${dir}`);
}

function cmdBuild(args: string[]) {
  const dir = args[0];
  if (!dir) usage();
  checkWhatItDoes(dir);
  const res = buildMod(dir);
  console.log(`Built mod ${res.id} (${res.folder}) in ${res.ms} ms -> ${res.distDir}`);
  for (const f of res.files) console.log(`  ${f}`);
}

async function cmdTest(args: string[]) {
  const target = args[0];
  if (!target) usage();
  const t0 = performance.now();
  if (existsSync(join(resolve(target), "mod.json"))) {
    const res = buildMod(target);
    console.log(`[build ${res.ms} ms] mod ${res.id} (${res.files.length} files)`);
  }
  const ok = await runOnce(target, parseTestArgs(args.slice(1)), undefined, t0);
  process.exit(ok ? 0 : 1);
}

// One SSH session for the whole watch, so a save costs one round trip, not a handshake.
// A save is acted on when mod.json's bytes change (editors fire several events per save,
// and a half-written file fails to parse and is retried on the next event).
function cmdWatch(args: string[]) {
  const dir = args[0];
  if (!dir) usage();
  const fullDir = resolve(dir);
  const manifestPath = join(fullDir, "mod.json");
  if (!existsSync(manifestPath)) {
    console.error(`no mod.json found in ${fullDir}`);
    process.exit(1);
  }
  const opts = parseTestArgs(args.slice(1));
  let session = new ModTestSession();
  let lastHash = "";
  let running = false;
  let again = false;
  let savedAt = 0;

  const runIfChanged = async () => {
    if (running) {
      again = true;
      return;
    }
    let text: string;
    try {
      text = readFileSync(manifestPath, "utf8");
    } catch {
      return;
    }
    const hash = createHash("sha256").update(text).digest("hex");
    if (hash === lastHash) {
      savedAt = 0;
      return;
    }
    try {
      JSON.parse(text.replace(/^\uFEFF/, ""));
    } catch {
      return;
    }
    lastHash = hash;
    running = true;
    const t0 = savedAt || performance.now();
    savedAt = 0;
    try {
      const res = buildMod(fullDir);
      console.log(`\n[watch] rebuilt mod ${res.id} in ${res.ms} ms`);
      if (!session.alive) session = new ModTestSession();
      await runOnce(fullDir, opts, session, t0);
      console.log(`[watch] save->result: ${((performance.now() - t0) / 1000).toFixed(2)}s (waiting for next save...)`);
    } catch (e) {
      console.error(`[watch] ${e instanceof Error ? e.message : e}`);
    } finally {
      running = false;
    }
    if (again) {
      again = false;
      await runIfChanged();
    }
  };

  void runIfChanged();
  watch(fullDir, (_ev, fname) => {
    if (fname !== "mod.json") return;
    savedAt ||= performance.now();
    void runIfChanged();
  });
  process.on("SIGINT", () => {
    session.close();
    process.exit(0);
  });
}

function findDevKitEditor(): string | null {
  const candidates = [
    process.env.ARK_DEVKIT_DIR ? join(process.env.ARK_DEVKIT_DIR, "Engine/Binaries/Win64/UE4Editor-Cmd.exe") : "",
    "C:\\Program Files\\Epic Games\\ARKDevKit\\Engine\\Binaries\\Win64\\UE4Editor-Cmd.exe",
    "D:\\Epic Games\\ARKDevKit\\Engine\\Binaries\\Win64\\UE4Editor-Cmd.exe",
    "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARKDevKit\\Engine\\Binaries\\Win64\\UE4Editor-Cmd.exe",
  ].filter(Boolean);
  for (const c of candidates) {
    if (existsSync(c)) return c;
  }
  return null;
}

function cmdCook(args: string[]) {
  const dir = args[0];
  if (!dir) usage();
  const fullDir = resolve(dir);
  const m = JSON.parse(readFileSync(join(fullDir, "mod.json"), "utf8")) as ModManifest;
  const folder = m.folder ? sanitizeFolder(m.folder) : sanitizeFolder(m.name);
  const editor = findDevKitEditor();
  if (!editor) {
    console.error(
      "ARK Dev Kit (UE4Editor-Cmd.exe) is not installed on this machine (checked ARK_DEVKIT_DIR, Epic Games, Steam).\n" +
        "  - For data-only mods (PrimalGameData, item stats, engrams, dino stat variants, spawn tables): use `bun tools/mod/mod.ts build <dir>` (needs no Dev Kit, runs in ~10 ms).\n" +
        "  - For editor-only assets (custom meshes, textures, materials, Kismet Blueprint bytecode graphs, terrain maps): install ARK Dev Kit via Epic Games Launcher and set ARK_DEVKIT_DIR."
    );
    process.exit(1);
  }
  const uproject = resolve(editor, "..", "..", "..", "..", "Projects", "ShooterGame", "ShooterGame.uproject");
  const modOutDir = join(fullDir, "dist", String(m.id));
  mkdirSync(modOutDir, { recursive: true });
  const cookArgs = [
    uproject,
    `-run=cook`,
    `-targetplatform=WindowsNoEditor+LinuxNoEditor`,
    `-cookonthefly=false`,
    `-unattended`,
    `-nopause`,
    `-moddir=${m.devKitModDir ?? folder}`,
    `-modoutputdir=${modOutDir}`,
  ];
  console.log(`[cook] invoking ARK Dev Kit: ${editor} ${cookArgs.join(" ")}`);
  const r = spawnSync(editor, cookArgs, { stdio: "inherit" });
  if (r.status !== 0) process.exit(r.status ?? 1);
  const pgdName = m.primalGameDataName || `PrimalGameData_BP_${folder}`;
  const guidHex = guidHexUpper(`arkmod:${m.id}:${folder}`);
  const modInfo = buildModInfo(folder, [folder]);
  const modMeta = buildModMeta({ primalGameDataPath: `/Game/Mods/${folder}/${pgdName}`, guidHex });
  const dotMod = buildDotMod(BigInt(m.id), [folder], modMeta);
  writeFileSync(join(modOutDir, "mod.info"), modInfo);
  writeFileSync(join(modOutDir, "modmeta.info"), modMeta);
  writeFileSync(join(fullDir, "dist", `${m.id}.mod`), dotMod);
  console.log(`[cook] packaged cooked Dev Kit mod ${m.id} -> ${join(fullDir, "dist")}`);
}

function cmdInspect(args: string[]) {
  const file = args[0];
  if (!file) usage();
  const buf = readFileSync(resolve(file));
  if (file.endsWith(".uasset") || file.endsWith(".umap")) {
    const p = parseUasset(buf);
    console.log(`${file} (${buf.length} bytes)`);
    console.log(`  UE4 ver=${p.ue4Version} lic=${p.licenseeVersion} flags=0x${p.packageFlags.toString(16)} header=${p.totalHeaderSize} trailing=0x${p.trailingMagic.toString(16)}`);
    console.log(`  names (${p.names.length}): ${p.names.slice(0, 20).join(", ")}${p.names.length > 20 ? " ..." : ""}`);
    console.log(`  imports (${p.imports.length}):`);
    p.imports.forEach((im, i) => console.log(`    [${-(i + 1)}] ${im.className} ${im.objectName} (outer=${im.outerIndex})`));
    console.log(`  exports (${p.exports.length}):`);
    p.exports.forEach((ex, i) => console.log(`    [${i + 1}] ${ex.objectName} cls=${ex.classIndex} sup=${ex.superIndex} out=${ex.outerIndex} sz=${ex.serialSize} @${ex.serialOffset}`));
    return;
  }
  console.log(`${file} (${buf.length} bytes): ${buf.subarray(0, 96).toString("hex")}`);
}

if (import.meta.main) {
  const [sub, ...rest] = process.argv.slice(2);
  if (!sub || sub === "-h" || sub === "--help" || sub === "help") usage();
  switch (sub) {
    case "new":
      cmdNew(rest);
      break;
    case "build":
      cmdBuild(rest);
      break;
    case "test":
      await cmdTest(rest);
      break;
    case "watch":
      cmdWatch(rest);
      break;
    case "cook":
      cmdCook(rest);
      break;
    case "inspect":
      cmdInspect(rest);
      break;
    default:
      console.error(`Unknown subcommand: ${sub}`);
      usage();
  }
}

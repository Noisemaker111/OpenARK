#!/usr/bin/env bun
// gen-creatures.ts — Generates panel `creatures.json` and `foods.json` from cooked UE4.5 `.uasset`s.
// Usage:
//   bun tools/sim/gen-creatures.ts                # offline: regenerate panel JSONs from tools/sim/cooked-taming.json
//   bun tools/sim/gen-creatures.ts --check        # offline: fail if panel JSONs drift from generated output
//   bun tools/sim/gen-creatures.ts --content DIR  # extract all 184 creatures + foods from cooked Content DIR, then generate
//   bun tools/sim/gen-creatures.ts --vps          # extract from VPS /srv/ark/server/ShooterGame/Content via `openark vps sh`, then generate
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { type ParsedPackage, resolveCdoChain } from "./uasset-props.ts";
import {
  type DinoTamingSpec,
  ENGINE_CONSTANTS,
  type FoodEffectivenessEntry,
  type FoodItemSpec,
  extractDinoSpec,
  extractFoodSpec,
  matchFoodEffectiveness,
} from "./taming.ts";

const REPO_ROOT = fileURLToPath(new URL("../../", import.meta.url));
export const COOKED_EXTRACT_PATH = path.join(REPO_ROOT, "tools/sim/cooked-taming.json");
export const HAND_META_PATH = path.join(REPO_ROOT, "tools/sim/hand-meta.json");
export const PANEL_CREATURES_PATH = path.join(REPO_ROOT, "ark-render/crates/panel/web/src/data/creatures.json");
export const PANEL_FOODS_PATH = path.join(REPO_ROOT, "ark-render/crates/panel/web/src/data/foods.json");

/** Non-taming / UI / graph-only fields that cooked taming CDOs do not directly encode (explicitly marked in `handFields`). */
export interface CreatureHandMeta {
  name: string;
  blueprintPath?: string;
  icon: string;
  violent: boolean;
  passive: boolean;
  dragWeight: number;
  baseDmg: number;
  baseXP: number;
  hatchMin: number;
  gestation: boolean;
  matureMin: number;
  matingMin: number;
  eggTempMin: number | null;
  eggTempMax: number | null;
  traps: string[];
}

export interface CookedTamingExtract {
  schemaVersion: 1;
  source: string;
  foods: FoodItemSpec[];
  creatures: Array<{ name: string; spec: DinoTamingSpec }>;
}

/** Standard ASE taming foods extracted directly from cooked `.uasset`s. */
export const STANDARD_FOOD_CATALOG: ReadonlyArray<{ path: string; label?: string; icon: string }> = [
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_XSmall", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_Small", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_Medium", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_Large", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_XLarge", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_Special", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawMutton", icon: "raw_prime_meat" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawPrimeMeat", icon: "raw_prime_meat" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawMeat", icon: "raw_prime_meat" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_CookedLambChop", icon: "raw_prime_meat" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_CookedPrimeMeat", icon: "raw_prime_meat" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_CookedMeat", icon: "raw_prime_meat" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawPrimeMeat_Fish", icon: "raw_prime_meat" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawMeat_Fish", icon: "raw_prime_meat" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_SpoiledMeat", icon: "raw_prime_meat" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Veggie_Savoroot", label: "Crops", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Berry_Mejoberry", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Berry_Amarberry", label: "Berries", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_SweetVeggieCake", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Honey", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_RareFlower", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_RareMushroom", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Chitin", icon: "kibble" },
  { path: "/Game/ScorchedEarth/CoreBlueprints/Resources/PrimalItemResource_Sulfur", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Resources/PrimalItemResource_Stone", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_CactusSap", icon: "kibble" },
  { path: "/Game/ScorchedEarth/CoreBlueprints/Resources/PrimalItemResource_CactusSap", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_BeerJar", icon: "kibble" },
  { path: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_BloodPack", icon: "kibble" },
  { path: "/Game/PrimalEarth/Test/PrimalItemConsumable_Egg_Gigant", label: "Giga Egg", icon: "egg" },
  { path: "/Game/PrimalEarth/Test/PrimalItemConsumable_Egg_Rex", label: "Rex Egg", icon: "egg" },
  { path: "/Game/PrimalEarth/Test/PrimalItemConsumable_Egg_Dodo", label: "Dodo Egg", icon: "egg" },
];

/** Explicit class disambiguations where multiple cooked BPs share a DescriptiveName or lack a matching DescriptiveName. */
const EXPLICIT_CLASS_MAP: Record<string, string> = {
  "Dire Polar Bear": "/Game/Mods/Ragnarok/Custom_Assets/Dinos/Polar_Bear/Polar_Bear",
  "Ice Golem": "/Game/PrimalEarth/Dinos/IceGolem/IceGolem_Character_BP",
  "Rock Elemental": "/Game/ScorchedEarth/Dinos/RockGolem/RockGolem_Character_BP",
  "Insect Swarm": "/Game/Genesis/Dinos/Swarms/InsectSwarmChar_BP",
  "Parakeet Fish School": "/Game/Genesis/Dinos/Swarms/MicrobeSwarmChar_BP",
  "Polar Purlovia": "/Game/PrimalEarth/Dinos/Purlovia/Purlovia_Character_BP_Polar",
  "Seeker": "/Game/Aberration/Dinos/Pteroteuthis/Pteroteuthis_Char_BP",
  "Glowbug": "/Game/Aberration/Dinos/Lightbug/Lightbug_Character_BaseBP",
  "Reaper King": "/Game/Aberration/Dinos/Nameless/Xenomorph_Character_BP_Male_Tamed",
  "Reaper Queen": "/Game/Aberration/Dinos/Nameless/Xenomorph_Character_BP_Female",
  "Subterranean Reaper King": "/Game/Aberration/Dinos/Nameless/Xenomorph_Character_BP_Male_Chupa",
  "Surface Reaper King": "/Game/Aberration/Dinos/Nameless/Xenomorph_Character_BP_Male_Surface",
  "Tek Giganotosaurus": "/Game/PrimalEarth/Dinos/Giganotosaurus/BionicGigant_Character_BP",
  "Mek": "/Game/Extinction/Dinos/Mek/Mek_Character_BP",
  "Exo-Mek": "/Game/Genesis2/Dinos/Exosuit/Exosuit_Character_BP",
  "Zomdodo": "/Game/PrimalEarth/Dinos/Dodo/ZombieDodo_Character_BP",
  "Ice Wyvern": "/Game/Mods/Ragnarok/Custom_Assets/Dinos/Wyvern/Ice_Wyvern/Ragnarok_Wyvern_Override_Ice",
  "Ferox": "/Game/Genesis/Dinos/Shapeshifter/Shapeshifter_Large/Shapeshifter_Large_Character_BP",
};

const CONTENT_SCAN_ROOTS = [
  "PrimalEarth/Dinos",
  "ScorchedEarth/Dinos",
  "Aberration/Dinos",
  "Extinction/Dinos",
  "Genesis/Dinos",
  "Genesis2/Dinos",
  "LostIsland/Dinos",
  "Fjordur/Dinos",
  "Valguero/Dinos",
  "Mods/Ragnarok",
  "Mods/Valguero",
  "Mods/CrystalIsles",
  "Mods/LostIsland",
  "Mods/FjordurOfficial",
  "Mods/TheCenter",
] as const;

const VARIANT_PENALTY_RE =
  /MissionVariants|SummonedDinos|TekCave|Gauntlet|Retrieve|Escort|Hunt|Race|Minion|Malfunctioned|Corrupt|Aberrant|Mega[A-Z]|Bone_|Ghost_|Alpha|Boss|Birthday|Bunny|Turkey|Adolescent|_Base$|_BaseBP$|_Interface$|_STA$|_Chupa$|_Lunar$|_Water$|_Rift$|_Cave$|_IceFishMission$|_Ocean$|_BreakNet$|_Aggressive|_Easy|_Med|_Hard|_TheCenter|_FJ$|_BossAdd|_RTS_/i;

function scoreBlueprintPath(p: string): number {
  let score = 0;
  if (VARIANT_PENALTY_RE.test(p)) score += 1000;
  if (p.startsWith("/Game/PrimalEarth/")) score -= 10;
  if (p.includes("/Mods/")) score += 20;
  return score + p.length * 0.01;
}

/** Strips dev test food (`SuperTestMeat`) and normalizes float noise while keeping exact gameplay numbers. */
function cleanFoodEntries(entries: readonly FoodEffectivenessEntry[] | undefined): FoodEffectivenessEntry[] {
  if (!entries) return [];
  return entries.filter((e) => !/SuperTestMeat/i.test(e.foodClass));
}

/** Derives diet directly from cooked `FoodEffectivenessMultipliers` instead of wiki tags. */
function inferDietFromCooked(spec: DinoTamingSpec, foods: readonly FoodItemSpec[]): "carnivore" | "herbivore" | "other" {
  const accepts = (name: string) => {
    const f = foods.find((x) => x.name === name);
    if (!f) return false;
    const eff = matchFoodEffectiveness(spec, f);
    return Boolean(eff && eff.foodMult > 0 && (eff.affinityOverride > 0 || eff.affinityMult > 0));
  };
  if (accepts("RawMeat") || accepts("RawPrimeMeat") || accepts("RawMeat_Fish") || accepts("SpoiledMeat")) {
    return "carnivore";
  }
  if (accepts("Berry_Mejoberry") || accepts("Veggie_Savoroot") || accepts("Berry_Amarberry")) {
    return "herbivore";
  }
  return "other";
}

/** Extracts all panel creatures + standard foods directly from cooked UE4.5 `.uasset`s under `contentDir`. */
export function extractAllFromContent(
  contentDir: string,
  handMeta: readonly CreatureHandMeta[],
): CookedTamingExtract {
  const cache = new Map<string, ParsedPackage>();

  // 1. Scan official Content folders once to index DescriptiveName -> canonical Blueprint paths.
  const files: string[] = [];
  const walk = (dir: string) => {
    let entries;
    try {
      entries = readdirSync(dir, { withFileTypes: true });
    } catch {
      return;
    }
    for (const e of entries) {
      const p = path.join(dir, e.name);
      if (e.isDirectory()) walk(p);
      else if (e.isFile() && /(_Character|_Char_BP|SwarmChar_BP|Wyvern_Override|Polar_Bear)\.uasset$|(_Character.*)\.uasset$/i.test(e.name)) {
        files.push(p);
      }
    }
  };
  for (const r of CONTENT_SCAN_ROOTS) walk(path.join(contentDir, r));

  const byDesc = new Map<string, string[]>();
  for (const f of files) {
    const rel = path.relative(contentDir, f).replace(/\\/g, "/").replace(/\.uasset$/i, "");
    const unrealPath = `/Game/${rel}`;
    try {
      const res = resolveCdoChain(unrealPath, contentDir, cache);
      const desc = typeof res.properties.DescriptiveName === "string" ? res.properties.DescriptiveName.trim().toLowerCase() : "";
      if (!desc) continue;
      const arr = byDesc.get(desc) ?? [];
      arr.push(unrealPath);
      byDesc.set(desc, arr);
    } catch {
      // ignore non-dino helper assets
    }
  }

  // 2. Extract standard taming food items from cooked .uasset files.
  const foods: FoodItemSpec[] = [];
  const seenFoodNames = new Set<string>();
  for (const entry of STANDARD_FOOD_CATALOG) {
    try {
      const spec = extractFoodSpec(entry.path, contentDir, cache);
      if (seenFoodNames.has(spec.name)) continue;
      seenFoodNames.add(spec.name);
      foods.push({
        ...spec,
        ...(entry.label ? { label: entry.label } : {}),
        icon: entry.icon,
      });
    } catch {
      // optional DLC food path may not exist at both locations
    }
  }

  // 3. Extract every panel creature by exact Blueprint class path.
  const creatures: Array<{ name: string; spec: DinoTamingSpec }> = [];
  const missing: string[] = [];
  for (const meta of handMeta) {
    const bp =
      EXPLICIT_CLASS_MAP[meta.name]
      ?? meta.blueprintPath
      ?? (byDesc.get(meta.name.toLowerCase()) ?? []).slice().sort((a, b) => scoreBlueprintPath(a) - scoreBlueprintPath(b))[0];
    if (!bp) {
      missing.push(meta.name);
      continue;
    }
    const rawSpec = extractDinoSpec(bp, contentDir, cache);
    const cleaned: DinoTamingSpec = {
      ...rawSpec,
      foods: cleanFoodEntries(rawSpec.foods),
      extraFoods: cleanFoodEntries(rawSpec.extraFoods),
    };
    creatures.push({ name: meta.name, spec: cleaned });
  }
  if (missing.length > 0) {
    throw new Error(`failed to match ${missing.length} panel creatures in cooked Content: ${missing.join(", ")}`);
  }

  return {
    schemaVersion: 1,
    source: "cooked-uasset",
    foods,
    creatures,
  };
}

/** Generated panel creature entry (backward-compatible with `bob.rs` + carries exact cooked `DinoTamingSpec`). */
export interface GeneratedPanelCreature {
  name: string;
  blueprintPath: string;
  icon: string;
  diet: "carnivore" | "herbivore" | "other";
  flyer: boolean;
  rideable: boolean;
  dragWeight: number;
  baseDmg: number;
  baseXP: number;
  hp: number;
  hpWild: number;
  torpor: number;
  torporWild: number;
  weight: number;
  headMult: number;
  violent: boolean;
  passive: boolean;
  aff0: number;
  affPL: number;
  foodPS: number;
  torporPS: number;
  hatchMin: number;
  gestation: boolean;
  matureMin: number;
  matingMin: number;
  eggTempMin: number | null;
  eggTempMax: number | null;
  traps: string[];
  taming: {
    eatIntervalSec: number;
    tameIneffectivenessByAffinity: number;
    baseFoodConsumptionRate: number;
    proneFoodMult: number;
    baseMaxFood: number;
    baseMaxTorpor: number;
    torporPerWildLevelFrac: number;
    torporBaseRecovery: number;
    koTorporRecoveryMult: number;
    foods: FoodEffectivenessEntry[];
    extraFoods?: FoodEffectivenessEntry[];
  };
  /** Fields not supplied by cooked taming `.uasset`s (explicitly marked as hand/preserved metadata). */
  handFields: string[];
}

/** Compact food entries for panel `creatures.json`: drops unused `foodPackagePath` while preserving exact matching semantics. */
function compactFoodEntries(entries: readonly FoodEffectivenessEntry[] | undefined): FoodEffectivenessEntry[] {
  if (!entries) return [];
  return entries.map(({ foodClass, foodMult, affinityMult, affinityOverride, priority }) => ({
    foodClass,
    foodMult,
    affinityMult,
    affinityOverride,
    priority,
  }));
}

/** Pure deterministic generator: turns `cooked-taming.json` + `hand-meta.json` into exact `creatures.json` + `foods.json` bytes. */
export function generatePanelJson(
  extract: CookedTamingExtract,
  handMeta: readonly CreatureHandMeta[],
): { creaturesJson: string; foodsJson: string; creatures: GeneratedPanelCreature[]; foods: FoodItemSpec[] } {
  const byName = new Map(extract.creatures.map((c) => [c.name, c.spec]));
  const creatures: GeneratedPanelCreature[] = [];

  for (const meta of handMeta) {
    const spec = byName.get(meta.name);
    if (!spec) throw new Error(`cooked extract missing creature '${meta.name}'`);

    const baseHp = spec.baseMaxHp ?? ENGINE_CONSTANTS.DEFAULT_BASE_MAX_HP;
    const hpWildFrac = spec.hpPerWildLevelFrac ?? ENGINE_CONSTANTS.DEFAULT_HP_PER_WILD_LEVEL_FRAC;
    const baseTorpor = spec.baseMaxTorpor;
    const torporWildFrac = spec.torporPerWildLevelFrac;
    const baseWeight = spec.baseMaxWeight ?? ENGINE_CONSTANTS.DEFAULT_BASE_MAX_WEIGHT;
    const foodPS = Math.abs(spec.baseFoodConsumptionRate) * spec.proneFoodMult;
    const torporPS = Math.abs(spec.torporBaseRecovery) * spec.koTorporRecoveryMult;
    const cookedDrag = spec.dragWeight && spec.dragWeight > 0 ? Math.round(spec.dragWeight) : null;

    const handFields = [
      "icon",
      "violent",
      "passive",
      ...(cookedDrag === null ? ["dragWeight"] : []),
      "baseDmg",
      "baseXP",
      "hatchMin",
      "gestation",
      "matureMin",
      "matingMin",
      "eggTempMin",
      "eggTempMax",
      "traps",
    ];

    creatures.push({
      name: meta.name,
      blueprintPath: spec.blueprintPath,
      icon: meta.icon,
      diet: inferDietFromCooked(spec, extract.foods),
      flyer: Boolean(spec.isFlyer),
      rideable: Boolean(spec.allowRiding),
      dragWeight: cookedDrag ?? meta.dragWeight,
      baseDmg: meta.baseDmg,
      baseXP: meta.baseXP,
      hp: Math.round(baseHp),
      hpWild: +(baseHp * hpWildFrac).toFixed(2),
      torpor: Math.round(baseTorpor),
      torporWild: +(baseTorpor * torporWildFrac).toFixed(2),
      weight: Math.round(baseWeight),
      headMult: spec.headshotMult ?? 1.0,
      violent: meta.violent,
      passive: meta.passive,
      aff0: +spec.requiredTameAffinity.toFixed(2),
      affPL: +spec.requiredTameAffinityPerLevel.toFixed(2),
      foodPS: +foodPS.toFixed(4),
      torporPS: +torporPS.toFixed(4),
      hatchMin: meta.hatchMin,
      gestation: meta.gestation,
      matureMin: meta.matureMin,
      matingMin: meta.matingMin,
      eggTempMin: meta.eggTempMin,
      eggTempMax: meta.eggTempMax,
      traps: meta.traps,
      taming: {
        eatIntervalSec: spec.eatIntervalSec,
        tameIneffectivenessByAffinity: spec.tameIneffectivenessByAffinity,
        baseFoodConsumptionRate: spec.baseFoodConsumptionRate,
        proneFoodMult: spec.proneFoodMult,
        baseMaxFood: spec.baseMaxFood,
        baseMaxTorpor: spec.baseMaxTorpor,
        torporPerWildLevelFrac: spec.torporPerWildLevelFrac,
        torporBaseRecovery: spec.torporBaseRecovery,
        koTorporRecoveryMult: spec.koTorporRecoveryMult,
        foods: compactFoodEntries(spec.foods),
        ...(spec.extraFoods && spec.extraFoods.length > 0 ? { extraFoods: compactFoodEntries(spec.extraFoods) } : {}),
      },
      handFields,
    });
  }

  return {
    creaturesJson: JSON.stringify(creatures) + "\n",
    foodsJson: JSON.stringify(extract.foods) + "\n",
    creatures,
    foods: extract.foods,
  };
}

/** Loads the committed cooked extract JSON (`tools/sim/cooked-taming.json`) for offline simulation & generation. */
export function loadCookedExtract(extractPath = COOKED_EXTRACT_PATH): CookedTamingExtract {
  if (!existsSync(extractPath)) {
    throw new Error(`cooked extract not found at ${extractPath}; run \`openark sim gen-panel --vps\` or \`--content <dir>\``);
  }
  return JSON.parse(readFileSync(extractPath, "utf8")) as CookedTamingExtract;
}

export function loadHandMeta(metaPath = HAND_META_PATH): CreatureHandMeta[] {
  if (!existsSync(metaPath)) {
    throw new Error(`hand-meta not found at ${metaPath}`);
  }
  return JSON.parse(readFileSync(metaPath, "utf8")) as CreatureHandMeta[];
}

/** Extracts cooked taming specs on the VPS against `/srv/ark/server/ShooterGame/Content` via `openark vps sh`. */
export function extractAllFromVps(handMeta: readonly CreatureHandMeta[]): CookedTamingExtract {
  const filesToUpload = [
    ["uasset-props.ts", path.join(REPO_ROOT, "tools/sim/uasset-props.ts")],
    ["taming-core.ts", path.join(REPO_ROOT, "tools/sim/taming-core.ts")],
    ["taming.ts", path.join(REPO_ROOT, "tools/sim/taming.ts")],
    ["gen-creatures.ts", path.join(REPO_ROOT, "tools/sim/gen-creatures.ts")],
  ] as const;

  const lines: string[] = [
    "set -euo pipefail",
    "WORK=/tmp/openark-sim-gen-$$",
    "trap 'rm -rf \"$WORK\"' EXIT",
    "mkdir -p \"$WORK/tools/sim\"",
  ];
  for (const [name, localPath] of filesToUpload) {
    const b64 = readFileSync(localPath).toString("base64");
    lines.push(`echo '${b64}' | base64 -d > "$WORK/tools/sim/${name}"`);
  }
  const metaB64 = Buffer.from(JSON.stringify(handMeta), "utf8").toString("base64");
  lines.push(`echo '${metaB64}' | base64 -d > "$WORK/tools/sim/hand-meta.json"`);
  lines.push(
    `bun -e 'import { extractAllFromContent, loadHandMeta } from "./tools/sim/gen-creatures.ts"; const ex = extractAllFromContent("/srv/ark/server/ShooterGame/Content", loadHandMeta("./tools/sim/hand-meta.json")); process.stdout.write(JSON.stringify(ex));' --cwd "$WORK"`,
  );
  // Run with cd "$WORK" so relative imports resolve cleanly.
  lines[lines.length - 1] =
    `cd "$WORK" && bun -e 'import { extractAllFromContent, loadHandMeta } from "./tools/sim/gen-creatures.ts"; const ex = extractAllFromContent("/srv/ark/server/ShooterGame/Content", loadHandMeta("./tools/sim/hand-meta.json")); process.stdout.write(JSON.stringify(ex));'`;

  const r = spawnSync(process.execPath, [path.join(REPO_ROOT, "tools/openark.ts"), "vps", "sh"], {
    input: lines.join("\n"),
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
  });
  if (r.status !== 0) {
    throw new Error(`VPS extraction failed (exit ${r.status}): ${r.stderr || r.stdout}`);
  }
  const jsonStart = r.stdout.indexOf("{");
  if (jsonStart < 0) {
    throw new Error(`VPS extraction produced no JSON: ${r.stdout.slice(0, 300)}`);
  }
  return JSON.parse(r.stdout.slice(jsonStart)) as CookedTamingExtract;
}

export async function runGenCreatures(argv: string[]): Promise<number> {
  const checkOnly = argv.includes("--check");
  const fromVps = argv.includes("--vps");
  const contentIdx = argv.indexOf("--content");
  const contentDir = contentIdx >= 0 ? argv[contentIdx + 1] : argv.find((a) => a.startsWith("--content="))?.slice("--content=".length);

  const handMeta = loadHandMeta();
  let extract: CookedTamingExtract;

  if (contentDir) {
    const t0 = performance.now();
    extract = extractAllFromContent(contentDir, handMeta);
    writeFileSync(COOKED_EXTRACT_PATH, JSON.stringify(extract) + "\n");
    console.log(
      `extracted ${extract.creatures.length} creatures + ${extract.foods.length} foods from ${contentDir} in ${(performance.now() - t0).toFixed(0)} ms`,
    );
  } else if (fromVps) {
    const t0 = performance.now();
    extract = extractAllFromVps(handMeta);
    writeFileSync(COOKED_EXTRACT_PATH, JSON.stringify(extract) + "\n");
    console.log(
      `extracted ${extract.creatures.length} creatures + ${extract.foods.length} foods from VPS in ${(performance.now() - t0).toFixed(0)} ms`,
    );
  } else {
    extract = loadCookedExtract();
  }

  const { creaturesJson, foodsJson, creatures, foods } = generatePanelJson(extract, handMeta);

  if (checkOnly) {
    const diskCreatures = existsSync(PANEL_CREATURES_PATH) ? readFileSync(PANEL_CREATURES_PATH, "utf8") : "";
    const diskFoods = existsSync(PANEL_FOODS_PATH) ? readFileSync(PANEL_FOODS_PATH, "utf8") : "";
    const diffs: string[] = [];
    if (diskCreatures !== creaturesJson) diffs.push(PANEL_CREATURES_PATH);
    if (diskFoods !== foodsJson) diffs.push(PANEL_FOODS_PATH);
    if (diffs.length > 0) {
      console.error(`panel data drift detected (hand-edited or stale): ${diffs.join(", ")}. Run \`bun tools/sim/gen-creatures.ts\`.`);
      return 1;
    }
    console.log(`panel data ok: ${creatures.length} creatures, ${foods.length} foods match cooked extract`);
    return 0;
  }

  mkdirSync(path.dirname(PANEL_CREATURES_PATH), { recursive: true });
  writeFileSync(PANEL_CREATURES_PATH, creaturesJson);
  writeFileSync(PANEL_FOODS_PATH, foodsJson);
  console.log(
    `generated ${creatures.length} creatures (${(creaturesJson.length / 1024).toFixed(1)} KB) + ${foods.length} foods (${(foodsJson.length / 1024).toFixed(1)} KB)`,
  );
  return 0;
}

if (import.meta.main) {
  process.exit(await runGenCreatures(process.argv.slice(2)));
}

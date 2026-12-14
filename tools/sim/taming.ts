// Cooked .uasset species/food extractor + settings loader for the binary-verified ASE taming simulator.
// Re-exports the shared pure-TS simulation engine from `./taming-core.ts` (also imported directly by panel/web).
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import {
  type ParsedPackage,
  type PropMap,
  type UPropObjRef,
  type UPropStruct,
  type UPropVal,
  mergeProps,
  parseExportProperties,
  resolveCdoChain,
  resolveIndex,
} from "./uasset-props.ts";
import {
  type DinoTamingSpec,
  ENGINE_CONSTANTS,
  type FoodEffectivenessEntry,
  type FoodItemSpec,
  type ServerTamingSettings,
  parseSettingsKv,
} from "./taming-core.ts";

export * from "./taming-core.ts";

function asNum(v: UPropVal | undefined, fallback: number): number {
  return typeof v === "number" && Number.isFinite(v) ? v : fallback;
}

function asArrayNum(v: UPropVal | undefined, idx: number, fallback: number): number {
  if (!Array.isArray(v) || idx >= v.length) return fallback;
  const x = v[idx];
  return typeof x === "number" && Number.isFinite(x) ? x : fallback;
}

function asBool(v: UPropVal | undefined, fallback: boolean): boolean {
  return typeof v === "boolean" ? v : fallback;
}

function asObjRef(v: UPropVal | undefined): UPropObjRef | null {
  return v && typeof v === "object" && !Array.isArray(v) && "$ref" in v ? (v as UPropObjRef) : null;
}

function parseFoodEntries(raw: UPropVal | undefined): FoodEffectivenessEntry[] {
  if (!Array.isArray(raw)) return [];
  const out: FoodEffectivenessEntry[] = [];
  for (const item of raw) {
    if (!item || typeof item !== "object" || Array.isArray(item)) continue;
    const s = item as UPropStruct;
    const parent = asObjRef(s.FoodItemParent);
    if (!parent?.objectName) continue;
    out.push({
      foodClass: parent.objectName,
      foodPackagePath: parent.packagePath ?? "",
      foodMult: asNum(s.FoodEffectivenessMultiplier, 1.0),
      affinityMult: asNum(s.AffinityEffectivenessMultiplier, 1.0),
      affinityOverride: asNum(s.AffinityOverride, 0.0),
      priority: asNum(s.UntamedFoodConsumptionPriority, 1.0),
    });
  }
  return out;
}

/** Extracts the headshot damage multiplier from cooked `BoneDamageAdjusters` (e.g. `c_head`, `Cnt_Head_JNT_SKL`, `c_neck4`). */
function extractHeadshotMult(raw: UPropVal | undefined): number {
  if (!Array.isArray(raw)) return 1.0;
  let headHit: number | null = null;
  let neckHit: number | null = null;
  for (const item of raw) {
    if (!item || typeof item !== "object" || Array.isArray(item)) continue;
    const s = item as UPropStruct;
    const bone = typeof s.BoneName === "string" ? s.BoneName : "";
    const mult = typeof s.DamageMultiplier === "number" && Number.isFinite(s.DamageMultiplier) ? s.DamageMultiplier : null;
    if (!bone || mult === null) continue;
    if (/head|skull|jaw|snout|beak|crest/i.test(bone)) {
      if (headHit === null || mult !== 1.0) headHit = mult;
    } else if (/neck/i.test(bone) && mult !== 1.0) {
      if (neckHit === null) neckHit = mult;
    }
  }
  const chosen = headHit ?? neckHit ?? 1.0;
  return +chosen.toFixed(3);
}

/**
 * Walks the Blueprint package inheritance chain child-to-parent to locate the active
 * `DinoCharacterStatusComponent` export (respecting `CharacterStatusComponentPriority` and per-BP export overrides).
 */
function resolveStatusComponent(
  pkgChain: readonly ParsedPackage[],
  contentDir: string,
  cache: Map<string, ParsedPackage>,
): { statusPath: string | null; statusProps: PropMap } {
  for (let pi = pkgChain.length - 1; pi >= 0; pi--) {
    const pkg = pkgChain[pi]!;
    const candidates: Array<{ pkgPath: string; prio: number; overrides: PropMap }> = [];
    for (const e of pkg.exports) {
      if (!/StatusComponent/i.test(e.objectName)) continue;
      const cls = resolveIndex(pkg, e.classIndex);
      if (!cls?.packagePath?.startsWith("/Game/")) continue;
      if (cls.objectName === "ObjectProperty" || cls.objectName === "Blueprint" || cls.objectName === "BlueprintGeneratedClass") {
        continue;
      }
      const overrides = parseExportProperties(pkg, e);
      const prio = typeof overrides.CharacterStatusComponentPriority === "number"
        ? overrides.CharacterStatusComponentPriority
        : 0;
      candidates.push({ pkgPath: cls.packagePath, prio, overrides });
    }
    if (candidates.length > 0) {
      candidates.sort((a, b) => a.prio - b.prio);
      const best = candidates[candidates.length - 1]!;
      const resolved = resolveCdoChain(best.pkgPath, contentDir, cache);
      return {
        statusPath: best.pkgPath,
        statusProps: mergeProps(resolved.properties, best.overrides),
      };
    }
  }
  return { statusPath: null, statusProps: {} };
}

/** Extracts a complete `DinoTamingSpec` directly from cooked UE4.5 `.uasset` files under `contentDir`. */
export function extractDinoSpec(
  dinoUnrealPath: string,
  contentDir: string,
  cache: Map<string, ParsedPackage> = new Map(),
): DinoTamingSpec {
  const res = resolveCdoChain(dinoUnrealPath, contentDir, cache);
  const p = res.properties;

  const dsRef = asObjRef(p.DinoSettingsClass);
  const dsPath = dsRef?.packagePath ?? null;
  let foods: FoodEffectivenessEntry[] = [];
  let extraFoods: FoodEffectivenessEntry[] = [];
  if (dsPath && dsPath.startsWith("/Game/")) {
    const ds = resolveCdoChain(dsPath, contentDir, cache);
    foods = parseFoodEntries(ds.properties.FoodEffectivenessMultipliers);
    extraFoods = parseFoodEntries(ds.properties.ExtraFoodEffectivenessMultipliers);
  }

  const { statusPath, statusProps } = resolveStatusComponent(res.pkgChain, contentDir, cache);

  const stem = res.chain[res.chain.length - 1] ?? path.basename(dinoUnrealPath, ".uasset");
  const desc = typeof p.DescriptiveName === "string" ? p.DescriptiveName.trim() : undefined;
  return {
    name: stem.replace(/_Character_BP_C$/i, "").replace(/_C$/i, ""),
    blueprintPath: dinoUnrealPath,
    dinoSettingsPath: dsPath,
    statusComponentPath: statusPath,
    requiredTameAffinity: asNum(p.RequiredTameAffinity, ENGINE_CONSTANTS.DEFAULT_REQUIRED_AFFINITY),
    requiredTameAffinityPerLevel: asNum(p.RequiredTameAffinityPerBaseLevel, ENGINE_CONSTANTS.DEFAULT_AFFINITY_PER_LEVEL),
    eatIntervalSec: asNum(p.TamingFoodConsumeInterval, ENGINE_CONSTANTS.DEFAULT_EAT_INTERVAL_S),
    tameIneffectivenessByAffinity: asNum(p.TameIneffectivenessByAffinity, ENGINE_CONSTANTS.DEFAULT_INEFFECTIVENESS_BY_AFFINITY),
    baseFoodConsumptionRate: asNum(
      statusProps.BaseFoodConsumptionRate,
      ENGINE_CONSTANTS.DEFAULT_BASE_FOOD_CONSUMPTION_RATE,
    ),
    proneFoodMult: asNum(
      statusProps.ProneWaterFoodConsumptionMultiplier,
      ENGINE_CONSTANTS.DEFAULT_PRONE_FOOD_MULT,
    ),
    baseMaxFood: asArrayNum(statusProps.MaxStatusValues, 4, ENGINE_CONSTANTS.DEFAULT_BASE_MAX_FOOD),
    baseMaxTorpor: asArrayNum(statusProps.MaxStatusValues, 2, ENGINE_CONSTANTS.DEFAULT_BASE_MAX_TORPOR),
    torporPerWildLevelFrac: asArrayNum(
      statusProps.AmountMaxGainedPerLevelUpValue,
      2,
      ENGINE_CONSTANTS.DEFAULT_TORPOR_PER_WILD_LEVEL_FRAC,
    ),
    torporBaseRecovery: asArrayNum(
      statusProps.RecoveryRateStatusValue,
      2,
      ENGINE_CONSTANTS.DEFAULT_TORPOR_BASE_RECOVERY,
    ),
    koTorporRecoveryMult: asNum(
      statusProps.KnockedOutTorpidityRecoveryRateMultiplier,
      ENGINE_CONSTANTS.DEFAULT_KO_TORPOR_MULT,
    ),
    foods,
    extraFoods,
    descriptiveName: desc,
    baseMaxHp: asArrayNum(statusProps.MaxStatusValues, 0, ENGINE_CONSTANTS.DEFAULT_BASE_MAX_HP),
    hpPerWildLevelFrac: asArrayNum(
      statusProps.AmountMaxGainedPerLevelUpValue,
      0,
      ENGINE_CONSTANTS.DEFAULT_HP_PER_WILD_LEVEL_FRAC,
    ),
    baseMaxWeight: asArrayNum(statusProps.MaxStatusValues, 7, ENGINE_CONSTANTS.DEFAULT_BASE_MAX_WEIGHT),
    headshotMult: extractHeadshotMult(p.BoneDamageAdjusters),
    isFlyer: asBool(p.bIsFlyerDino, false),
    allowRiding: asBool(p.bAllowRiding, false),
    dragWeight: asNum(p.DragWeight, 0),
    supportsWakingTame: asBool(p.bSupportWakingTame, false),
    preventSleepingTame: asBool(p.bPreventSleepingTame, false),
    canBeTamed: asBool(p.bCanBeTamed, true),
    preventWildTaming: asBool(p.bPreventWildTaming, false),
  };
}

/** Extracts a food item's `BaseAmountToAdd` for Food, `GlobalTameAffinityMultiplier`, and inheritance chain from cooked `.uasset`s. */
export function extractFoodSpec(
  foodUnrealPath: string,
  contentDir: string,
  cache: Map<string, ParsedPackage> = new Map(),
): FoodItemSpec {
  const res = resolveCdoChain(foodUnrealPath, contentDir, cache);
  const raw = res.properties.UseItemAddCharacterStatusValues;
  let baseFood = 0;
  if (Array.isArray(raw)) {
    for (const entry of raw) {
      if (!entry || typeof entry !== "object" || Array.isArray(entry)) continue;
      const s = entry as UPropStruct;
      if (s.StatusValueType === "EPrimalCharacterStatusValue::Food") {
        baseFood = asNum(s.BaseAmountToAdd, 0);
        break;
      }
    }
  }
  const stem = res.chain[res.chain.length - 1] ?? path.basename(foodUnrealPath, ".uasset");
  const gtam = asNum(res.properties.GlobalTameAffinityMultiplier, 1.0);
  const desc = typeof res.properties.DescriptiveNameBase === "string" ? res.properties.DescriptiveNameBase.trim() : undefined;
  return {
    name: stem.replace(/^PrimalItemConsumable_/i, "").replace(/^PrimalItemResource_/i, "").replace(/_C$/i, ""),
    blueprintPath: foodUnrealPath,
    inheritanceChain: res.chain,
    baseFoodValue: baseFood,
    ...(gtam !== 1.0 ? { globalTameAffinityMult: gtam } : {}),
    ...(desc ? { label: desc } : {}),
  };
}

/** Resolves a friendly short name ("para", "raptor", "argent", "rex") or full `/Game/...` path. */
export const DINO_ALIASES: Record<string, string> = {
  para: "/Game/PrimalEarth/Dinos/Para/Para_Character_BP",
  parasaur: "/Game/PrimalEarth/Dinos/Para/Para_Character_BP",
  raptor: "/Game/PrimalEarth/Dinos/Raptor/Raptor_Character_BP",
  argent: "/Game/PrimalEarth/Dinos/Argentavis/Argent_Character_BP",
  argentavis: "/Game/PrimalEarth/Dinos/Argentavis/Argent_Character_BP",
  argy: "/Game/PrimalEarth/Dinos/Argentavis/Argent_Character_BP",
  rex: "/Game/PrimalEarth/Dinos/Rex/Rex_Character_BP",
  trike: "/Game/PrimalEarth/Dinos/Trike/Trike_Character_BP",
  triceratops: "/Game/PrimalEarth/Dinos/Trike/Trike_Character_BP",
  dodo: "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP",
  anky: "/Game/PrimalEarth/Dinos/Ankylo/Ankylo_Character_BP",
  ankylo: "/Game/PrimalEarth/Dinos/Ankylo/Ankylo_Character_BP",
  ankylosaurus: "/Game/PrimalEarth/Dinos/Ankylo/Ankylo_Character_BP",
  doed: "/Game/PrimalEarth/Dinos/Doedicurus/Doed_Character_BP",
  ptero: "/Game/PrimalEarth/Dinos/Ptero/Ptero_Character_BP",
  giga: "/Game/PrimalEarth/Dinos/Giganotosaurus/Gigant_Character_BP",
  theri: "/Game/PrimalEarth/Dinos/Therizinosaurus/Therizino_Character_BP",
};

export const FOOD_ALIASES: Record<string, string> = {
  mejoberry: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Berry_Mejoberry",
  mejo: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Berry_Mejoberry",
  amarberry: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Berry_Amarberry",
  rawmeat: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawMeat",
  meat: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawMeat",
  prime: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawPrimeMeat",
  rawprime: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawPrimeMeat",
  rawprimemeat: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawPrimeMeat",
  mutton: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawMutton",
  rawmutton: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawMutton",
  fish: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawMeat_Fish",
  rawfish: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawMeat_Fish",
  primefish: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawPrimeMeat_Fish",
  kibble_basic: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_XSmall",
  kibble_simple: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_Small",
  kibble_regular: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_Medium",
  kibble_superior: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_Large",
  kibble_exceptional: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_XLarge",
  kibble_extraordinary: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_Special",
  veggie: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Veggie_Savoroot",
  savoroot: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Veggie_Savoroot",
  cake: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_SweetVeggieCake",
  honey: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Honey",
  spoiled: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_SpoiledMeat",
};

export function resolveDinoAlias(nameOrPath: string): string {
  return DINO_ALIASES[nameOrPath.trim().toLowerCase()] ?? nameOrPath;
}

export function resolveFoodAlias(nameOrPath: string): string {
  return FOOD_ALIASES[nameOrPath.trim().toLowerCase()] ?? nameOrPath;
}

export function loadSettingsFile(filePath: string): ServerTamingSettings {
  if (!existsSync(filePath)) throw new Error(`settings file not found: ${filePath}`);
  return parseSettingsKv(readFileSync(filePath, "utf8"));
}

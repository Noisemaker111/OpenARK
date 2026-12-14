// Binary-verified ASE (UE 4.5) taming simulator + cooked .uasset species/food extractor + live calibration check.
// Formulas verified directly from ShooterGame.exe / ShooterGameServer PDB disassembly:
//   - APrimalDinoCharacter::ServerSleepingTick: affinity_gain = food_base_aff * GameMode->TamingSpeedMultiplier * 4.0
//   - APrimalDinoCharacter::ConsumeInventoryFoodItem: food_restored = item_food * FoodEffectivenessMultiplier;
//     base_aff = AffinityOverride > 0 ? AffinityOverride : item_food * AffinityEffectivenessMultiplier
//   - UPrimalCharacterStatusComponent::GetDinoFoodConsumptionRateMultiplier:
//     wild sleeping food_drain = |BaseFoodConsumptionRate| * ProneWaterFoodConsumptionMultiplier
//                                * DinoCharacterFoodDrainMultiplier * WildDinoCharacterFoodDrainMultiplier
//   - UPrimalCharacterStatusComponent::GetStatusValueRecoveryRate(Torpidity):
//     wild KO torpor_drain = |RecoveryRateStatusValue[2]| * KnockedOutTorpidityRecoveryRateMultiplier
//                            * pow(max_torpor / base_torpor, 0.525) * WildDinoTorporDrainMultiplier
import { existsSync, readFileSync } from "node:fs";
import path from "node:path";
import {
  type PropMap,
  type UPropObjRef,
  type UPropStruct,
  type UPropVal,
  resolveCdoChain,
  resolveIndex,
  unrealToAssetFile,
} from "./uasset-props.ts";

/** Hardcoded engine constants verified from ShooterGame.exe PDB disassembly. */
export const ENGINE_CONSTANTS = {
  /** `ServerSleepingTick`: `TamingSpeedMultiplier * 4.0f` (`0x499FDA8`). */
  OFFICIAL_TAMING_BASE_MULT: 4.0,
  /** `APrimalDinoCharacter` CDO default (`0x499F930`). */
  DEFAULT_EAT_INTERVAL_S: 1.4,
  /** `APrimalDinoCharacter` CDO default (`0x49A00B0`). */
  DEFAULT_REQUIRED_AFFINITY: 100.0,
  /** `APrimalDinoCharacter` CDO default (`0x499FDE0`). */
  DEFAULT_AFFINITY_PER_LEVEL: 5.0,
  /** `APrimalDinoCharacter` CDO default (`0x499FF24`). */
  DEFAULT_INEFFECTIVENESS_BY_AFFINITY: 20.0,
  /** `UPrimalCharacterStatusComponent` CDO default (`0x499FCE4`). */
  DEFAULT_KO_TORPOR_MULT: 3.0,
  /** `UPrimalCharacterStatusComponent::GetStatusValueRecoveryRate` (`0x499F710`). */
  WILD_TORPOR_LEVEL_EXPONENT: 0.525,
  /** Native `AmountMaxGainedPerLevelUpValue[2]` (Torpidity) wild gain fraction per level. */
  DEFAULT_TORPOR_PER_WILD_LEVEL_FRAC: 0.06,
  /** Native `RecoveryRateStatusValue[2]` (Torpidity) base recovery rate. */
  DEFAULT_TORPOR_BASE_RECOVERY: -0.1,
} as const;

export interface FoodEffectivenessEntry {
  foodClass: string;
  foodPackagePath: string;
  foodMult: number;
  affinityMult: number;
  affinityOverride: number;
  priority: number;
}

export interface DinoTamingSpec {
  name: string;
  blueprintPath: string;
  dinoSettingsPath: string | null;
  statusComponentPath: string | null;
  requiredTameAffinity: number;
  requiredTameAffinityPerLevel: number;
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
}

export interface FoodItemSpec {
  name: string;
  blueprintPath: string;
  inheritanceChain: string[];
  baseFoodValue: number;
}

export interface ServerTamingSettings {
  tamingSpeedMultiplier: number;
  dinoFoodDrainMultiplier: number;
  wildDinoFoodDrainMultiplier: number;
  wildDinoTorporDrainMultiplier: number;
}

export const DEFAULT_STOCK_SETTINGS: ServerTamingSettings = {
  tamingSpeedMultiplier: 1.0,
  dinoFoodDrainMultiplier: 1.0,
  wildDinoFoodDrainMultiplier: 1.0,
  wildDinoTorporDrainMultiplier: 1.0,
};

export const LIVE_ISLAND_SETTINGS: ServerTamingSettings = {
  tamingSpeedMultiplier: 15.0,
  dinoFoodDrainMultiplier: 1.0,
  wildDinoFoodDrainMultiplier: 1.3,
  wildDinoTorporDrainMultiplier: 0.8,
};

export interface TamingSimInput {
  dino: DinoTamingSpec;
  food: FoodItemSpec;
  level: number;
  settings: ServerTamingSettings;
  /** Initial missing food (0 = fresh KO at full food, >0 = pre-starved). */
  initialFoodMissing?: number;
  /** Optional explicit max food (if wild food points were rolled on an instance). */
  maxFoodOverride?: number;
  /** Optional simulation timestep in seconds for tick-by-tick verification (default 1/30). */
  tickDt?: number;
}

export interface TamingSimResult {
  dino: string;
  level: number;
  food: string;
  requiredAffinity: number;
  affinityPerBite: number;
  foodPerBite: number;
  bitesNeeded: number;
  foodDrainPerSec: number;
  torporMax: number;
  torporDrainPerSec: number;
  torporWindowSec: number;
  eatIntervalSec: number;
  tameTimeSec: number;
  /** True when the dino wakes up before finishing without narcotics/narcoberries. */
  needsNarcotics: boolean;
  /** Minimum narcotics (40 torpor each) required if needsNarcotics is true. */
  minNarcotics: number;
  /** Taming effectiveness in [0, 1] assuming zero post-KO damage. */
  effectiveness: number;
  bonusLevels: number;
  finalLevel: number;
  /** Tick-by-tick simulated tame time (s) using exact ServerSleepingTick state machine. */
  tickSimulatedTimeSec: number;
  /** Tick-by-tick total bites eaten. */
  tickSimulatedBites: number;
  /** What rate-limited the tame: "food_drain" or "eat_interval" (e.g. when starved or huge food drain). */
  bottleneck: "food_drain" | "eat_interval";
}

function asNum(v: UPropVal | undefined, fallback: number): number {
  return typeof v === "number" && Number.isFinite(v) ? v : fallback;
}

function asArrayNum(v: UPropVal | undefined, idx: number, fallback: number): number {
  if (!Array.isArray(v) || idx >= v.length) return fallback;
  const x = v[idx];
  return typeof x === "number" && Number.isFinite(x) ? x : fallback;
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

/** Extracts a complete `DinoTamingSpec` directly from cooked UE4.5 `.uasset` files under `contentDir`. */
export function extractDinoSpec(dinoUnrealPath: string, contentDir: string): DinoTamingSpec {
  const cache = new Map();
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

  // Locate the dino's DinoCharacterStatusComponent class export from the package exports.
  let statusPath: string | null = null;
  let statusProps: PropMap = {};
  const scExp = res.pkg.exports.find((e) => {
    if (!/StatusComponent/i.test(e.objectName)) return false;
    const cls = resolveIndex(res.pkg, e.classIndex);
    return Boolean(cls?.packagePath?.startsWith("/Game/"));
  });
  if (scExp) {
    const cls = resolveIndex(res.pkg, scExp.classIndex);
    if (cls?.packagePath) {
      statusPath = cls.packagePath;
      statusProps = resolveCdoChain(statusPath, contentDir, cache).properties;
    }
  }

  const stem = res.chain[res.chain.length - 1] ?? path.basename(dinoUnrealPath, ".uasset");
  return {
    name: stem.replace(/_Character_BP_C$/i, "").replace(/_C$/i, ""),
    blueprintPath: dinoUnrealPath,
    dinoSettingsPath: dsPath,
    statusComponentPath: statusPath,
    requiredTameAffinity: asNum(p.RequiredTameAffinity, ENGINE_CONSTANTS.DEFAULT_REQUIRED_AFFINITY),
    requiredTameAffinityPerLevel: asNum(p.RequiredTameAffinityPerBaseLevel, ENGINE_CONSTANTS.DEFAULT_AFFINITY_PER_LEVEL),
    eatIntervalSec: asNum(p.TamingFoodConsumeInterval, ENGINE_CONSTANTS.DEFAULT_EAT_INTERVAL_S),
    tameIneffectivenessByAffinity: asNum(p.TameIneffectivenessByAffinity, ENGINE_CONSTANTS.DEFAULT_INEFFECTIVENESS_BY_AFFINITY),
    baseFoodConsumptionRate: asNum(statusProps.BaseFoodConsumptionRate, -0.025),
    proneFoodMult: asNum(statusProps.ProneWaterFoodConsumptionMultiplier, 1.0),
    baseMaxFood: asArrayNum(statusProps.MaxStatusValues, 4, 1000.0),
    baseMaxTorpor: asArrayNum(statusProps.MaxStatusValues, 2, 150.0),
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
  };
}

/** Extracts a food item's `BaseAmountToAdd` for Food + its Blueprint inheritance chain directly from cooked `.uasset`s. */
export function extractFoodSpec(foodUnrealPath: string, contentDir: string): FoodItemSpec {
  const res = resolveCdoChain(foodUnrealPath, contentDir);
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
  return {
    name: stem.replace(/^PrimalItemConsumable_/i, "").replace(/_C$/i, ""),
    blueprintPath: foodUnrealPath,
    inheritanceChain: res.chain,
    baseFoodValue: baseFood,
  };
}

function findTableMatch(table: readonly FoodEffectivenessEntry[], chain: readonly string[]): FoodEffectivenessEntry | null {
  for (let i = chain.length - 1; i >= 0; i--) {
    const cls = chain[i]!;
    for (let j = table.length - 1; j >= 0; j--) {
      if (table[j]!.foodClass.toLowerCase() === cls.toLowerCase()) {
        return table[j]!;
      }
    }
  }
  return null;
}

/**
 * Matches a food item against `FoodEffectivenessMultipliers` AND `ExtraFoodEffectivenessMultipliers`,
 * mirroring `APrimalDinoCharacter::ConsumeInventoryFoodItem` (`0x6b41b9` + `0x6b43ae`):
 * when both match (e.g. `Kibble_Base` in base table + `Kibble_Base_XSmall` in extra table),
 * `FoodEffectivenessMultiplier` multiplies both entries and `Extra`'s `AffinityOverride` takes precedence.
 */
export function matchFoodEffectiveness(dino: DinoTamingSpec, food: FoodItemSpec): FoodEffectivenessEntry | null {
  const base = findTableMatch(dino.foods, food.inheritanceChain);
  const extra = findTableMatch(dino.extraFoods ?? [], food.inheritanceChain);
  if (!base && !extra) return null;
  if (base && !extra) return base;
  if (!base && extra) return extra;
  return {
    foodClass: extra!.foodClass,
    foodPackagePath: extra!.foodPackagePath,
    foodMult: base!.foodMult * extra!.foodMult,
    affinityMult: base!.affinityMult * extra!.affinityMult,
    affinityOverride: extra!.affinityOverride > 0 ? extra!.affinityOverride : base!.affinityOverride,
    priority: extra!.priority || base!.priority,
  };
}

/** Parses `live-settings.kv` (from the server) into `ServerTamingSettings`. */
export function parseSettingsKv(kvText: string): ServerTamingSettings {
  const map = new Map<string, number>();
  for (const line of kvText.split(/\r?\n/)) {
    const eq = line.indexOf("=");
    if (eq < 0) continue;
    const k = line.slice(0, eq).trim().toLowerCase();
    const v = Number(line.slice(eq + 1).trim());
    if (k && Number.isFinite(v)) map.set(k, v);
  }
  return {
    tamingSpeedMultiplier: map.get("tamingspeedmultiplier") ?? 1.0,
    dinoFoodDrainMultiplier: map.get("dinocharacterfooddrainmultiplier") ?? 1.0,
    wildDinoFoodDrainMultiplier: map.get("wilddinocharacterfooddrainmultiplier") ?? 1.0,
    wildDinoTorporDrainMultiplier: map.get("wilddinotorpordrainmultiplier") ?? 1.0,
  };
}

/** Runs both the exact analytical calculation AND a tick-by-tick `ServerSleepingTick` simulation. */
export function simulateTaming(input: TamingSimInput): TamingSimResult {
  const { dino, food, level, settings } = input;
  const eff = matchFoodEffectiveness(dino, food);
  if (!eff || eff.foodMult <= 0) {
    throw new Error(`${dino.name} does not eat ${food.name} (no positive FoodEffectivenessMultipliers entry)`);
  }

  const requiredAffinity = dino.requiredTameAffinity + dino.requiredTameAffinityPerLevel * level;
  const foodPerBite = food.baseFoodValue * eff.foodMult;
  const baseAff = eff.affinityOverride > 0 ? eff.affinityOverride : foodPerBite * eff.affinityMult;
  const affinityPerBite = baseAff * settings.tamingSpeedMultiplier * ENGINE_CONSTANTS.OFFICIAL_TAMING_BASE_MULT;
  if (affinityPerBite <= 0) {
    throw new Error(`${food.name} gives 0 affinity to ${dino.name}`);
  }

  const bitesNeeded = Math.max(1, Math.ceil(requiredAffinity / affinityPerBite));
  const foodDrainPerSec = Math.max(
    1e-6,
    Math.abs(dino.baseFoodConsumptionRate)
      * dino.proneFoodMult
      * settings.dinoFoodDrainMultiplier
      * settings.wildDinoFoodDrainMultiplier,
  );

  const torporMax = dino.baseMaxTorpor * (1 + dino.torporPerWildLevelFrac * (level - 1));
  const torporRatio = torporMax / Math.max(1e-6, dino.baseMaxTorpor);
  const torporDrainPerSec =
    Math.abs(dino.torporBaseRecovery)
    * dino.koTorporRecoveryMult
    * Math.pow(torporRatio, ENGINE_CONSTANTS.WILD_TORPOR_LEVEL_EXPONENT)
    * settings.wildDinoTorporDrainMultiplier;
  const torporWindowSec = torporMax / Math.max(1e-6, torporDrainPerSec);

  // Tick-by-tick simulation matching APrimalDinoCharacter::ServerSleepingTick:
  // Every tick dt: food drains by foodDrainPerSec * dt; if (t - lastEat) > eatInterval and (maxFood - curFood) >= foodPerBite:
  //   eat 1 item: curFood += foodPerBite, affinity += affinityPerBite, ineffectiveness += TameIneffectivenessByAffinity / affinityPerBite, lastEat = t.
  const dt = input.tickDt ?? 1 / 30;
  const maxFood = input.maxFoodOverride ?? dino.baseMaxFood;
  let curFood = Math.max(0, maxFood - (input.initialFoodMissing ?? 0));
  let curAffinity = 0;
  let ineffectiveness = 0;
  let lastEat = 0;
  let simTime = 0;
  let simBites = 0;
  const maxSimSec = Math.max(86_400, (bitesNeeded * Math.max(foodPerBite / foodDrainPerSec, dino.eatIntervalSec)) * 2 + 60);

  while (curAffinity < requiredAffinity && simTime < maxSimSec) {
    simTime += dt;
    curFood = Math.max(0, curFood - foodDrainPerSec * dt);
    if (simTime - lastEat >= dino.eatIntervalSec && maxFood - curFood >= foodPerBite - 1e-4) {
      lastEat = simTime;
      curFood = Math.min(maxFood, curFood + foodPerBite);
      curAffinity += affinityPerBite;
      ineffectiveness += dino.tameIneffectivenessByAffinity / affinityPerBite;
      simBites += 1;
    }
  }

  const timePerBiteDrain = foodPerBite / foodDrainPerSec;
  const bottleneck: "food_drain" | "eat_interval" =
    dino.eatIntervalSec > timePerBiteDrain || (input.initialFoodMissing ?? 0) >= foodPerBite * bitesNeeded
      ? "eat_interval"
      : "food_drain";

  // Analytical time matches tick-by-tick:
  // If unstarved (initialFoodMissing == 0): each bite needs max(foodPerBite / foodDrainPerSec, eatIntervalSec).
  const initialMissing = input.initialFoodMissing ?? 0;
  const analyticalTimeSec =
    initialMissing >= foodPerBite * bitesNeeded
      ? bitesNeeded * dino.eatIntervalSec
      : Math.max(
          bitesNeeded * dino.eatIntervalSec,
          Math.max(0, bitesNeeded * foodPerBite - initialMissing) / foodDrainPerSec,
        );

  const effectiveness = 1 / (1 + ineffectiveness);
  const bonusLevels = Math.floor(level * 0.5 * effectiveness);
  const needsNarcotics = simTime > torporWindowSec;
  const torporShortfall = Math.max(0, simTime * torporDrainPerSec - torporMax * 0.9);
  const minNarcotics = needsNarcotics ? Math.ceil(torporShortfall / 40) : 0;

  return {
    dino: dino.name,
    level,
    food: food.name,
    requiredAffinity,
    affinityPerBite,
    foodPerBite,
    bitesNeeded,
    foodDrainPerSec,
    torporMax,
    torporDrainPerSec,
    torporWindowSec,
    eatIntervalSec: dino.eatIntervalSec,
    tameTimeSec: analyticalTimeSec,
    needsNarcotics,
    minNarcotics,
    effectiveness,
    bonusLevels,
    finalLevel: level + bonusLevels,
    tickSimulatedTimeSec: simTime,
    tickSimulatedBites: simBites,
    bottleneck,
  };
}

export interface LiveTameSample {
  worldTime: number;
  level: number;
  affinity: number;
  requiredAffinity: number;
  food: number;
  maxFood: number;
  torpor: number;
  maxTorpor: number;
  lastEat: number;
  eatInterval: number;
}

export interface TameCalibrationReport {
  samples: number;
  spanSec: number;
  measuredFoodDrainPerSec: number | null;
  predictedFoodDrainPerSec: number;
  foodDrainRelErrorPct: number | null;
  measuredTorporDrainPerSec: number | null;
  predictedTorporDrainPerSec: number;
  torporDrainRelErrorPct: number | null;
  measuredTorporMax: number | null;
  predictedTorporMax: number;
  measuredRequiredAffinity: number | null;
  predictedRequiredAffinity: number;
  measuredAffinityPerBite: number | null;
  predictedAffinityPerBite: number;
  pass: boolean;
}

/** Parses `SAMPLE ...` or `B<n> wt=...` lines from a live server tame probe capture. */
export function parseLiveTameLog(text: string): LiveTameSample[] {
  const out: LiveTameSample[] = [];
  for (const line of text.split(/\r?\n/)) {
    const wt = /\b(?:world_t|wt)=([0-9.]+)/.exec(line);
    const food = /\bfood=([0-9.]+)\/([0-9.]+)/.exec(line);
    if (!wt || !food) continue;
    const torp = /\btorpor=([0-9.]+)\/([0-9.]+)/.exec(line);
    const aff = /\baff=([0-9.]+)/.exec(line);
    const req = /\breq=([0-9.]+)/.exec(line);
    const lvl = /\blvl=(\d+)/.exec(line);
    const lastEat = /\blast_eat=([0-9.]+)/.exec(line);
    const interval = /\binterval=([0-9.]+)/.exec(line);
    out.push({
      worldTime: Number(wt[1]),
      level: lvl ? Number(lvl[1]) : 0,
      affinity: aff ? Number(aff[1]) : 0,
      requiredAffinity: req ? Number(req[1]) : 0,
      food: Number(food[1]),
      maxFood: Number(food[2]),
      torpor: torp ? Number(torp[1]) : 0,
      maxTorpor: torp ? Number(torp[2]) : 0,
      lastEat: lastEat ? Number(lastEat[1]) : 0,
      eatInterval: interval ? Number(interval[1]) : 0,
    });
  }
  return out;
}

/** Compares a simulator prediction against a real live server capture (`SAMPLE` / `B<n>` lines). */
export function calibrateAgainstLiveLog(
  sim: TamingSimResult,
  samples: readonly LiveTameSample[],
  tolerancePct = 2.0,
): TameCalibrationReport {
  if (samples.length < 2) {
    throw new Error(`need at least 2 live samples for calibration, got ${samples.length}`);
  }
  const first = samples[0]!;
  const last = samples[samples.length - 1]!;
  const spanSec = last.worldTime - first.worldTime;

  // Measure food drain only over non-eating intervals (where affinity did not increase).
  let drainFood = 0;
  let drainDt = 0;
  let torporDrop = 0;
  let torporDt = 0;
  const affDeltas: number[] = [];
  for (let i = 1; i < samples.length; i++) {
    const prev = samples[i - 1]!;
    const cur = samples[i]!;
    const dt = cur.worldTime - prev.worldTime;
    if (dt <= 0) continue;
    if (cur.affinity === prev.affinity && cur.food <= prev.food) {
      drainFood += prev.food - cur.food;
      drainDt += dt;
    }
    if (cur.affinity > prev.affinity) {
      affDeltas.push(cur.affinity - prev.affinity);
    }
    if (prev.torpor > 0 && cur.torpor > 0 && cur.torpor <= prev.torpor) {
      torporDrop += prev.torpor - cur.torpor;
      torporDt += dt;
    }
  }

  const measuredFoodDrain = drainDt > 5 ? drainFood / drainDt : null;
  const measuredTorporDrain = torporDt > 5 ? torporDrop / torporDt : null;
  const measuredTorporMax = first.maxTorpor > 0 ? first.maxTorpor : null;
  const measuredReqAff = first.requiredAffinity > 0 ? first.requiredAffinity : null;
  const measuredAffPerBite = affDeltas.length > 0 ? Math.min(...affDeltas) : null;

  const relErr = (meas: number | null, pred: number) =>
    meas !== null && pred > 0 ? (Math.abs(meas - pred) / pred) * 100 : null;

  const foodErr = relErr(measuredFoodDrain, sim.foodDrainPerSec);
  const torporErr = relErr(measuredTorporDrain, sim.torporDrainPerSec);
  const reqErr = relErr(measuredReqAff, sim.requiredAffinity);
  const torpMaxErr = relErr(measuredTorporMax, sim.torporMax);
  const affErr = relErr(measuredAffPerBite, sim.affinityPerBite);

  const checks = [foodErr, torporErr, reqErr, torpMaxErr, affErr].filter((x): x is number => x !== null);
  const pass = checks.length > 0 && checks.every((e) => e <= tolerancePct);

  return {
    samples: samples.length,
    spanSec,
    measuredFoodDrainPerSec: measuredFoodDrain,
    predictedFoodDrainPerSec: sim.foodDrainPerSec,
    foodDrainRelErrorPct: foodErr,
    measuredTorporDrainPerSec: measuredTorporDrain,
    predictedTorporDrainPerSec: sim.torporDrainPerSec,
    torporDrainRelErrorPct: torporErr,
    measuredTorporMax,
    predictedTorporMax: sim.torporMax,
    measuredRequiredAffinity: measuredReqAff,
    predictedRequiredAffinity: sim.requiredAffinity,
    measuredAffinityPerBite: measuredAffPerBite,
    predictedAffinityPerBite: sim.affinityPerBite,
    pass,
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
  dodo: "/Game/PrimalEarth/Dinos/Dodo/Dodo_Character_BP",
  anky: "/Game/PrimalEarth/Dinos/Ankylo/Ankylo_Character_BP",
  ankylo: "/Game/PrimalEarth/Dinos/Ankylo/Ankylo_Character_BP",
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
  mutton: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_RawMutton",
  kibble_basic: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_XSmall",
  kibble_simple: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_Small",
  kibble_regular: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_Medium",
  kibble_superior: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_Large",
  kibble_exceptional: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_XLarge",
  kibble_extraordinary: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_Special",
  veggie: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Veggie_Savoroot",
  savoroot: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Veggie_Savoroot",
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

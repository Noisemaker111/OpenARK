// Pure-TypeScript binary-verified ASE (UE 4.5) taming & knockout engine.
// Zero Node imports: shared directly by both `tools/sim/` and `ark-render/crates/panel/web/`.
// Formulas verified directly from ShooterGame.exe / ShooterGameServer PDB disassembly:
//   - APrimalDinoCharacter::ServerSleepingTick: affinity_gain = food_base_aff * GameMode->TamingSpeedMultiplier * 4.0
//   - APrimalDinoCharacter::ConsumeInventoryFoodItem: food_restored = item_food * FoodEffectivenessMultiplier;
//     base_aff = (AffinityOverride > 0 ? AffinityOverride : item_food * AffinityEffectivenessMultiplier)
//                * GlobalTameAffinityMultiplier
//   - UPrimalCharacterStatusComponent::GetDinoFoodConsumptionRateMultiplier:
//     wild sleeping food_drain = |BaseFoodConsumptionRate| * ProneWaterFoodConsumptionMultiplier
//                                * DinoCharacterFoodDrainMultiplier * WildDinoCharacterFoodDrainMultiplier
//   - UPrimalCharacterStatusComponent::GetStatusValueRecoveryRate(Torpidity):
//     wild KO torpor_drain = |RecoveryRateStatusValue[2]| * KnockedOutTorpidityRecoveryRateMultiplier
//                            * pow(max_torpor / base_torpor, 0.525) * WildDinoTorporDrainMultiplier

/** Hardcoded engine constants verified from ShooterGame.exe / ShooterGameServer PDB & cooked CDOs. */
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
  /** Native `UPrimalCharacterStatusComponent::MaxStatusValues[0]` (Health). */
  DEFAULT_BASE_MAX_HP: 100.0,
  /** `DinoCharacterStatusComponent_BP` `AmountMaxGainedPerLevelUpValue[0]` (Health wild gain fraction). */
  DEFAULT_HP_PER_WILD_LEVEL_FRAC: 0.2,
  /** Native `UPrimalCharacterStatusComponent::MaxStatusValues[2]` (Torpidity). */
  DEFAULT_BASE_MAX_TORPOR: 100.0,
  /** Native `UPrimalCharacterStatusComponent::MaxStatusValues[4]` (Food). */
  DEFAULT_BASE_MAX_FOOD: 100.0,
  /** `DinoCharacterStatusComponent_BP` `MaxStatusValues[7]` (Weight). */
  DEFAULT_BASE_MAX_WEIGHT: 100.0,
  /** Native `AmountMaxGainedPerLevelUpValue[2]` (Torpidity) wild gain fraction per level. */
  DEFAULT_TORPOR_PER_WILD_LEVEL_FRAC: 0.06,
  /** Native `RecoveryRateStatusValue[2]` (Torpidity) base recovery rate. */
  DEFAULT_TORPOR_BASE_RECOVERY: -0.1,
  /** `DinoCharacterStatusComponent_BP` default `BaseFoodConsumptionRate`. */
  DEFAULT_BASE_FOOD_CONSUMPTION_RATE: -0.01,
  /** `DinoCharacterStatusComponent_BP` default `ProneWaterFoodConsumptionMultiplier`. */
  DEFAULT_PRONE_FOOD_MULT: 0.05,
  /** Cooked `DmgType_ProjectileWithImpactFX_Tranq` + Longneck Dart: 26 dmg * 8.5 torpor. */
  TRANQ_DART_TORPOR: 221.0,
  /** Cooked Shocking Tranq Dart: 26 dmg * 17 torpor. */
  SHOCKING_DART_TORPOR: 442.0,
  /** Cooked Crossbow Tranq Arrow (`DmgType_ProjectileWithImpactFX_Tranq`: 2x instant + 2.5x DoT = 4.5x * 35 dmg). */
  TRANQ_ARROW_TORPOR: 157.5,
  /** Cooked Crossbow base hit damage for Tranq Arrow. */
  TRANQ_ARROW_DAMAGE: 35.0,
  /** Torpor added per Narcotic (`PrimalItemConsumable_Narcotic`). */
  NARCOTIC_TORPOR: 40.0,
} as const;

export interface FoodEffectivenessEntry {
  foodClass: string;
  foodPackagePath?: string;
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
  // Optional cooked combat/metadata fields extracted alongside taming stats.
  descriptiveName?: string;
  baseMaxHp?: number;
  hpPerWildLevelFrac?: number;
  baseMaxWeight?: number;
  headshotMult?: number;
  isFlyer?: boolean;
  allowRiding?: boolean;
  dragWeight?: number;
  supportsWakingTame?: boolean;
  preventSleepingTame?: boolean;
  canBeTamed?: boolean;
  preventWildTaming?: boolean;
}

export interface FoodItemSpec {
  name: string;
  blueprintPath: string;
  inheritanceChain: string[];
  baseFoodValue: number;
  /** Cooked `GlobalTameAffinityMultiplier` (e.g. 1.25 for Raw Mutton, 0.4 for Raw Fish Meat; default 1.0). */
  globalTameAffinityMult?: number;
  /** Cooked `DescriptiveNameBase` for UI display (e.g. "Basic Kibble", "Mejoberry"). */
  label?: string;
  /** Panel icon slug for UI rendering. */
  icon?: string;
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

export interface KnockoutSpec {
  baseMaxHp: number;
  hpPerWildLevelFrac: number;
  baseMaxTorpor: number;
  torporPerWildLevelFrac: number;
  headshotMult: number;
}

export interface KnockoutResult {
  avgHp: number;
  torpor: number;
  darts: number;
  shock: number;
  arrows: number;
  killRisk: boolean;
}

export interface PanelFoodPick {
  preferred: FoodItemSpec | null;
  secondary: FoodItemSpec | null;
  staple: FoodItemSpec | null;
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

/** Exact wild torpor at `level` (`MaxStatusValues[2] * (1 + AmountMaxGainedPerLevelUpValue[2] * (level - 1))`). */
export function computeTorporAtLevel(baseMaxTorpor: number, torporPerWildLevelFrac: number, level: number): number {
  return baseMaxTorpor * (1 + torporPerWildLevelFrac * Math.max(0, level - 1));
}

/** Knockout shot counts and kill-risk estimate from cooked creature stats and weapon damage/torpor constants. */
export function computeKnockout(spec: KnockoutSpec, wildLvl: number): KnockoutResult {
  const lvl = Math.max(1, wildLvl);
  const avgHpPts = Math.max(0, (lvl - 1) / 7);
  const avgHp = Math.round(spec.baseMaxHp * (1 + spec.hpPerWildLevelFrac * avgHpPts));
  const torpor = Math.round(computeTorporAtLevel(spec.baseMaxTorpor, spec.torporPerWildLevelFrac, lvl));
  const head = spec.headshotMult > 0 ? spec.headshotMult : 1.0;
  const darts = Math.ceil(torpor / (ENGINE_CONSTANTS.TRANQ_DART_TORPOR * head));
  const shock = Math.ceil(torpor / (ENGINE_CONSTANTS.SHOCKING_DART_TORPOR * head));
  const arrows = Math.ceil(torpor / (ENGINE_CONSTANTS.TRANQ_ARROW_TORPOR * head));
  const killRisk = arrows * ENGINE_CONSTANTS.TRANQ_ARROW_DAMAGE * head > avgHp * 0.85;
  return { avgHp, torpor, darts, shock, arrows, killRisk };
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
  const globalAffMult = food.globalTameAffinityMult ?? 1.0;
  const rawBaseAff = eff.affinityOverride > 0 ? eff.affinityOverride : foodPerBite * eff.affinityMult;
  const baseAff = rawBaseAff * globalAffMult;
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

  const torporMax = computeTorporAtLevel(dino.baseMaxTorpor, dino.torporPerWildLevelFrac, level);
  const torporRatio = torporMax / Math.max(1e-6, dino.baseMaxTorpor);
  const torporDrainPerSec =
    Math.abs(dino.torporBaseRecovery)
    * dino.koTorporRecoveryMult
    * Math.pow(torporRatio, ENGINE_CONSTANTS.WILD_TORPOR_LEVEL_EXPONENT)
    * settings.wildDinoTorporDrainMultiplier;
  const torporWindowSec = torporMax / Math.max(1e-6, torporDrainPerSec);

  const initialMissing = input.initialFoodMissing ?? 0;
  const timePerBiteDrain = foodPerBite / foodDrainPerSec;
  const bottleneck: "food_drain" | "eat_interval" =
    dino.eatIntervalSec > timePerBiteDrain || initialMissing >= foodPerBite * bitesNeeded
      ? "eat_interval"
      : "food_drain";

  // Analytical time matches tick-by-tick:
  // If unstarved (initialFoodMissing == 0): each bite needs max(foodPerBite / foodDrainPerSec, eatIntervalSec).
  const analyticalTimeSec =
    initialMissing >= foodPerBite * bitesNeeded
      ? bitesNeeded * dino.eatIntervalSec
      : Math.max(
          bitesNeeded * dino.eatIntervalSec,
          Math.max(0, bitesNeeded * foodPerBite - initialMissing) / foodDrainPerSec,
        );

  // Tick-by-tick simulation matching APrimalDinoCharacter::ServerSleepingTick:
  // Every tick dt: food drains by foodDrainPerSec * dt; if (t - lastEat) >= eatInterval and (maxFood - curFood) >= foodPerBite:
  //   eat 1 item: curFood += foodPerBite, affinity += affinityPerBite, ineffectiveness += TameIneffectivenessByAffinity / affinityPerBite, lastEat = t.
  // For multi-hour edge cases (> 4 h), compute exact per-bite state analytically so UI never spins millions of ticks.
  const dt = input.tickDt ?? 1 / 30;
  let simTime = 0;
  let simBites = 0;
  let ineffectiveness = 0;
  if (analyticalTimeSec <= 14_400 && bitesNeeded <= 5000) {
    const maxFood = input.maxFoodOverride ?? dino.baseMaxFood;
    const eatThreshold = Math.min(foodPerBite, maxFood);
    let curFood = Math.max(0, maxFood - initialMissing);
    let curAffinity = 0;
    let lastEat = 0;
    const maxSimSec = Math.max(86_400, (bitesNeeded * Math.max(timePerBiteDrain, dino.eatIntervalSec)) * 2 + 60);

    while (curAffinity < requiredAffinity && simTime < maxSimSec) {
      simTime += dt;
      curFood = Math.max(0, curFood - foodDrainPerSec * dt);
      if (simTime - lastEat >= dino.eatIntervalSec && maxFood - curFood >= eatThreshold - 1e-4) {
        lastEat = simTime;
        curFood = Math.min(maxFood, curFood + foodPerBite);
        curAffinity += affinityPerBite;
        ineffectiveness += dino.tameIneffectivenessByAffinity / affinityPerBite;
        simBites += 1;
      }
    }
  } else {
    simTime = analyticalTimeSec;
    simBites = bitesNeeded;
    ineffectiveness = (dino.tameIneffectivenessByAffinity / affinityPerBite) * bitesNeeded;
  }

  const effectiveness = 1 / (1 + ineffectiveness);
  const bonusLevels = Math.floor(level * 0.5 * effectiveness);
  const needsNarcotics = simTime > torporWindowSec;
  const torporShortfall = Math.max(0, simTime * torporDrainPerSec - torporMax * 0.9);
  const minNarcotics = needsNarcotics ? Math.ceil(torporShortfall / ENGINE_CONSTANTS.NARCOTIC_TORPOR) : 0;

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

const KIBBLE_TIER_ORDER = [
  "Kibble_Base_XSmall",
  "Kibble_Base_Small",
  "Kibble_Base_Medium",
  "Kibble_Base_Large",
  "Kibble_Base_XLarge",
  "Kibble_Base_Special",
] as const;

function foodAffinityAndFood(dino: DinoTamingSpec, food: FoodItemSpec): { baseAff: number; foodPerBite: number } | null {
  const eff = matchFoodEffectiveness(dino, food);
  if (!eff || eff.foodMult <= 0) return null;
  const foodPerBite = food.baseFoodValue * eff.foodMult;
  const rawBaseAff = eff.affinityOverride > 0 ? eff.affinityOverride : foodPerBite * eff.affinityMult;
  const baseAff = rawBaseAff * (food.globalTameAffinityMult ?? 1.0);
  if (baseAff <= 0 || foodPerBite <= 0) return null;
  return { baseAff, foodPerBite };
}

/**
 * Picks the creature's real taming foods directly from its cooked `FoodEffectivenessMultipliers`:
 * - `preferred`: lowest kibble tier hitting max kibble affinity (or highest-affinity food if no kibble)
 * - `secondary`: best common non-kibble food (Raw Prime Meat, Savoroot/Crops, Raw Prime Fish, etc.)
 * - `staple`: standard everyday food (Raw Meat, Mejoberry, Raw Fish Meat, Spoiled Meat, etc.)
 */
export function pickPanelFoods(dino: DinoTamingSpec, catalog: readonly FoodItemSpec[]): PanelFoodPick {
  const valid: Array<{ food: FoodItemSpec; baseAff: number; foodPerBite: number; isKibble: boolean }> = [];
  for (const food of catalog) {
    const res = foodAffinityAndFood(dino, food);
    if (!res) continue;
    const isKibble = food.name.startsWith("Kibble_Base_");
    valid.push({ food, baseAff: res.baseAff, foodPerBite: res.foodPerBite, isKibble });
  }
  if (valid.length === 0) return { preferred: null, secondary: null, staple: null };

  // Preferred kibble: pick the lowest kibble tier that hits the creature's max kibble affinity.
  const kibbles = valid.filter((v) => v.isKibble);
  let preferred: FoodItemSpec | null = null;
  if (kibbles.length > 0) {
    const maxKibAff = Math.max(...kibbles.map((k) => k.baseAff));
    const bestKibbles = kibbles
      .filter((k) => k.baseAff >= maxKibAff - 1e-3)
      .sort(
        (a, b) =>
          KIBBLE_TIER_ORDER.indexOf(a.food.name as (typeof KIBBLE_TIER_ORDER)[number])
          - KIBBLE_TIER_ORDER.indexOf(b.food.name as (typeof KIBBLE_TIER_ORDER)[number]),
      );
    // Only prefer kibble if it actually has a real kibble affinity (> 60) or no non-kibble beats it.
    const bestNonKib = valid.filter((v) => !v.isKibble).sort((a, b) => b.baseAff - a.baseAff)[0];
    if (bestKibbles[0] && (maxKibAff > 60 || !bestNonKib || maxKibAff >= bestNonKib.baseAff)) {
      preferred = bestKibbles[0].food;
    }
  }

  const nonKibbles = valid.filter((v) => !v.isKibble);
  const byName = (n: string) => nonKibbles.find((v) => v.food.name === n)?.food ?? null;

  if (!preferred) {
    const best = [...valid].sort((a, b) => b.baseAff - a.baseAff)[0];
    preferred = best?.food ?? null;
  }

  // Secondary (best practical natural food): Raw Prime Meat / Crops / Raw Prime Fish / else highest non-kibble.
  const secondary =
    (byName("RawPrimeMeat") && preferred?.name !== "RawPrimeMeat" ? byName("RawPrimeMeat") : null)
    ?? (byName("Veggie_Savoroot") && preferred?.name !== "Veggie_Savoroot" ? byName("Veggie_Savoroot") : null)
    ?? (byName("RawPrimeMeat_Fish") && preferred?.name !== "RawPrimeMeat_Fish" ? byName("RawPrimeMeat_Fish") : null)
    ?? [...nonKibbles].filter((v) => v.food.name !== preferred?.name).sort((a, b) => b.baseAff - a.baseAff)[0]?.food
    ?? null;

  // Staple (basic/everyday food): Raw Meat / Mejoberry / Raw Fish Meat / Spoiled Meat / else lowest non-kibble.
  const staple =
    byName("RawMeat")
    ?? byName("Berry_Mejoberry")
    ?? byName("RawMeat_Fish")
    ?? byName("SpoiledMeat")
    ?? [...nonKibbles].filter((v) => v.food.name !== preferred?.name).sort((a, b) => a.baseAff - b.baseAff)[0]?.food
    ?? preferred;

  return { preferred, secondary, staple };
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

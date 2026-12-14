// Panel taming & knockout adapter: calls the exact shared binary-verified `simulateTaming` & `computeKnockout`
// engine from `tools/sim/taming-core.ts` using generated cooked `.uasset` data (`creatures.json` + `foods.json`).
import foodsRaw from "../data/foods.json";
import type { CreatureSpec } from "./types";
import {
  type DinoTamingSpec,
  type FoodItemSpec,
  type KnockoutResult,
  type ServerTamingSettings,
  type TamingSimResult,
  computeKnockout,
  pickPanelFoods,
  simulateTaming,
} from "../../../../../../tools/sim/taming-core";

export type { FoodItemSpec, KnockoutResult, ServerTamingSettings, TamingSimResult };

export const FOODS: FoodItemSpec[] = foodsRaw as FoodItemSpec[];

export interface PanelFoodTame {
  food: FoodItemSpec;
  label: string;
  icon: string;
  count: number;
  minutes: number;
  narcotics: number;
  sim: TamingSimResult;
}

export interface PanelTamingSummary {
  preferred: PanelFoodTame | null;
  secondary: PanelFoodTame | null;
  staple: PanelFoodTame | null;
  minNarc: number;
  maxNarc: number;
  /** Best food tame time in minutes (for summary headlines and benchmarks). */
  kibbleMin: number;
}

/** Converts a generated `CreatureSpec` from `creatures.json` into a `DinoTamingSpec` for `simulateTaming`. */
export function toDinoTamingSpec(c: CreatureSpec): DinoTamingSpec {
  return {
    name: c.name,
    blueprintPath: c.blueprintPath,
    dinoSettingsPath: null,
    statusComponentPath: null,
    requiredTameAffinity: c.aff0,
    requiredTameAffinityPerLevel: c.affPL,
    ...c.taming,
  };
}

/** Runs `simulateTaming` directly for a panel creature and a specific food (by name, label, blueprint path, or spec). */
export function simulateCreatureTame(
  c: CreatureSpec,
  foodOrKey: string | FoodItemSpec,
  wildLvl: number,
  settings: ServerTamingSettings,
): TamingSimResult {
  const food =
    typeof foodOrKey === "string"
      ? FOODS.find(
          (f) =>
            f.name.toLowerCase() === foodOrKey.toLowerCase()
            || (f.label ?? "").toLowerCase() === foodOrKey.toLowerCase()
            || f.blueprintPath.toLowerCase() === foodOrKey.toLowerCase(),
        )
      : foodOrKey;
  if (!food) throw new Error(`unknown panel food '${String(foodOrKey)}'`);
  return simulateTaming({
    dino: toDinoTamingSpec(c),
    food,
    level: wildLvl,
    settings,
  });
}

export function knockoutStats(c: CreatureSpec, wildLvl: number): KnockoutResult {
  const hpWildFrac = c.hp > 0 ? c.hpWild / c.hp : 0.2;
  return computeKnockout(
    {
      baseMaxHp: c.hp,
      hpPerWildLevelFrac: hpWildFrac,
      baseMaxTorpor: c.taming.baseMaxTorpor,
      torporPerWildLevelFrac: c.taming.torporPerWildLevelFrac,
      headshotMult: c.headMult,
    },
    wildLvl,
  );
}

function runFoodOption(dino: DinoTamingSpec, food: FoodItemSpec | null, wildLvl: number, settings: ServerTamingSettings): PanelFoodTame | null {
  if (!food) return null;
  const sim = simulateTaming({ dino, food, level: wildLvl, settings });
  return {
    food,
    label: food.label ?? food.name,
    icon: food.icon ?? "kibble",
    count: sim.bitesNeeded,
    minutes: sim.tameTimeSec / 60,
    narcotics: sim.minNarcotics,
    sim,
  };
}

/** Computes live-accurate taming numbers for `c` using the shared `simulateTaming` engine and the map's live settings. */
export function tamingStats(c: CreatureSpec, wildLvl: number, settings: ServerTamingSettings): PanelTamingSummary {
  const dino = toDinoTamingSpec(c);
  const pick = pickPanelFoods(dino, FOODS);
  const preferred = runFoodOption(dino, pick.preferred, wildLvl, settings);
  const secondary =
    pick.secondary && pick.secondary.name !== pick.preferred?.name
      ? runFoodOption(dino, pick.secondary, wildLvl, settings)
      : null;
  const staple =
    pick.staple && pick.staple.name !== pick.preferred?.name && pick.staple.name !== pick.secondary?.name
      ? runFoodOption(dino, pick.staple, wildLvl, settings)
      : null;
  const narcs = [preferred, secondary, staple].filter((x): x is PanelFoodTame => x !== null).map((x) => x.narcotics);
  return {
    preferred,
    secondary,
    staple,
    minNarc: narcs.length ? Math.min(...narcs) : 0,
    maxNarc: narcs.length ? Math.max(...narcs) : 0,
    kibbleMin: preferred?.minutes ?? 0,
  };
}

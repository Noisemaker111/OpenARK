// Scenario (c): Taming calibration — spawn a wild Parasaur near a possessed player pawn,
// KO it, measure live sleeping food/torpor drain rates, feed Mejoberries through real
// `ServerSleepingTick` -> `ConsumeInventoryFoodItem`, and assert every metric matches
// Tier-0 `openark sim tame` within 1%.
import { existsSync } from "node:fs";
import {
  DEFAULT_STOCK_SETTINGS,
  ENGINE_CONSTANTS,
  type DinoTamingSpec,
  type FoodItemSpec,
  type ServerTamingSettings,
  extractDinoSpec,
  extractFoodSpec,
  resolveDinoAlias,
  resolveFoodAlias,
  simulateTaming,
} from "../taming.ts";
import path from "node:path";
import type { SimScenarioContext, SimScenarioResult } from "../runner.ts";

const PC_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerControllerBlueprint.PlayerControllerBlueprint_C";
const PLAYER_PAWN_CLASS = "/Game/PrimalEarth/CoreBlueprints/PlayerPawnTest_Male.PlayerPawnTest_Male_C";
const PARA_CLASS = "/Game/PrimalEarth/Dinos/Para/Para_Character_BP.Para_Character_BP_C";
const MEJO_CLASS = "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Berry_Mejoberry.PrimalItemConsumable_Berry_Mejoberry_C";

function findLocalContentDir(explicit: string | null): string | null {
  const candidates = [
    explicit,
    process.env.ARK_CONTENT_DIR,
    process.env.ARK_DIR ? path.join(process.env.ARK_DIR, "ShooterGame", "Content") : undefined,
    "/srv/ark/server/ShooterGame/Content",
    "C:\\Program Files (x86)\\Steam\\steamapps\\common\\ARK\\ShooterGame\\Content",
    "D:\\SteamLibrary\\steamapps\\common\\ARK\\ShooterGame\\Content",
  ];
  for (const c of candidates) {
    if (c && existsSync(path.join(c, "PrimalEarth", "Dinos", "Para", "Para_Character_BP.uasset"))) return c;
  }
  return null;
}

function relErrPct(live: number, sim: number): number {
  if (Math.abs(sim) < 1e-9) return Math.abs(live) < 1e-9 ? 0 : 100;
  return (Math.abs(live - sim) / Math.abs(sim)) * 100;
}

/** Fallback CDO reader via `sim.sock` when cooked `.uasset`s aren't on the local Windows machine. */
async function buildSpecFromServerCdo(ctx: SimScenarioContext, dinoPtr: string): Promise<{ dino: DinoTamingSpec; food: FoodItemSpec }> {
  const cdo = `cdo:${PARA_CLASS}`;
  const statusCdo =
    "cdo:/Game/PrimalEarth/CoreBlueprints/DinoCharacterStatusComponent_BP_Para.DinoCharacterStatusComponent_BP_Para_C";
  const cdoProps = await ctx.client.getProps<Record<string, number>>(cdo, [
    "RequiredTameAffinity",
    "RequiredTameAffinityPerBaseLevel",
    "TamingFoodConsumeInterval",
  ]);
  const statusCdoProps = await ctx.client.getProps<Record<string, number>>(statusCdo, [
    "MaxStatusValues[2]",
    "MaxStatusValues[4]",
  ]);
  const liveProps = await ctx.client.getProps<Record<string, number>>(dinoPtr, [
    "MyCharacterStatusComponent.BaseFoodConsumptionRate",
    "MyCharacterStatusComponent.ProneWaterFoodConsumptionMultiplier",
    "MyCharacterStatusComponent.KnockedOutTorpidityRecoveryRateMultiplier",
    "MyCharacterStatusComponent.RecoveryRateStatusValue[2]",
    "MyCharacterStatusComponent.AmountMaxGainedPerLevelUpValue[2]",
  ]);

  const dino: DinoTamingSpec = {
    name: "Para",
    blueprintPath: PARA_CLASS,
    dinoSettingsPath: null,
    statusComponentPath: null,
    requiredTameAffinity: Number(cdoProps["RequiredTameAffinity"]),
    requiredTameAffinityPerLevel: Number(cdoProps["RequiredTameAffinityPerBaseLevel"]),
    eatIntervalSec: Number(cdoProps["TamingFoodConsumeInterval"]) || ENGINE_CONSTANTS.DEFAULT_EAT_INTERVAL_S,
    tameIneffectivenessByAffinity: ENGINE_CONSTANTS.DEFAULT_INEFFECTIVENESS_BY_AFFINITY,
    baseFoodConsumptionRate: Number(liveProps["MyCharacterStatusComponent.BaseFoodConsumptionRate"]),
    proneFoodMult: Number(liveProps["MyCharacterStatusComponent.ProneWaterFoodConsumptionMultiplier"]),
    baseMaxFood: Number(statusCdoProps["MaxStatusValues[4]"]) || 1500,
    baseMaxTorpor: Number(statusCdoProps["MaxStatusValues[2]"]) || 150,
    torporPerWildLevelFrac:
      Number(liveProps["MyCharacterStatusComponent.AmountMaxGainedPerLevelUpValue[2]"]) ||
      ENGINE_CONSTANTS.DEFAULT_TORPOR_PER_WILD_LEVEL_FRAC,
    torporBaseRecovery:
      Number(liveProps["MyCharacterStatusComponent.RecoveryRateStatusValue[2]"]) || ENGINE_CONSTANTS.DEFAULT_TORPOR_BASE_RECOVERY,
    koTorporRecoveryMult:
      Number(liveProps["MyCharacterStatusComponent.KnockedOutTorpidityRecoveryRateMultiplier"]) ||
      ENGINE_CONSTANTS.DEFAULT_KO_TORPOR_MULT,
    foods: [
      {
        foodClass: "PrimalItemConsumable_Berry_Mejoberry_C",
        foodPackagePath: MEJO_CLASS,
        foodMult: 1.0,
        affinityMult: 1.0,
        affinityOverride: 30.0,
        priority: 1,
      },
    ],
  };
  const food: FoodItemSpec = {
    name: "Mejoberry",
    blueprintPath: MEJO_CLASS,
    inheritanceChain: ["PrimalItemConsumable_Berry_Mejoberry_C"],
    baseFoodValue: 30.0,
  };
  return { dino, food };
}

export async function run(ctx: SimScenarioContext): Promise<SimScenarioResult> {
  const settings = await ctx.step("read_server_taming_settings", async (): Promise<ServerTamingSettings> => {
    const vals = await ctx.client.getProps<Record<string, number>>("gamemode", [
      "TamingSpeedMultiplier",
      "DinoCharacterFoodDrainMultiplier",
      "WildDinoCharacterFoodDrainMultiplier",
      "WildDinoTorporDrainMultiplier",
    ]);
    const pos = (v: unknown, fb: number) => (typeof v === "number" && Number.isFinite(v) && v > 0 ? v : fb);
    return {
      tamingSpeedMultiplier: pos(vals.TamingSpeedMultiplier, DEFAULT_STOCK_SETTINGS.tamingSpeedMultiplier),
      dinoFoodDrainMultiplier: pos(vals.DinoCharacterFoodDrainMultiplier, DEFAULT_STOCK_SETTINGS.dinoFoodDrainMultiplier),
      wildDinoFoodDrainMultiplier: pos(vals.WildDinoCharacterFoodDrainMultiplier, DEFAULT_STOCK_SETTINGS.wildDinoFoodDrainMultiplier),
      wildDinoTorporDrainMultiplier: pos(vals.WildDinoTorporDrainMultiplier, DEFAULT_STOCK_SETTINGS.wildDinoTorporDrainMultiplier),
    };
  });

  // Spawn a possessed player pawn nearby so the wild dino stays unstasis'd and is never dehydrated.
  await ctx.step("spawn_observer_player_pawn", async () => {
    const pc = await ctx.client.spawn(PC_CLASS, { location: [-5000, 400, 22_000] });
    ctx.cleanup(async () => {
      await ctx.client.destroy(pc.actor);
    });
    const pawn = await ctx.client.spawn(PLAYER_PAWN_CLASS, { location: [-5000, 400, 22_000] });
    ctx.cleanup(async () => {
      await ctx.client.destroy(pawn.actor);
    });
    await ctx.client.callUFunc(pc.actor, "Possess", [pawn.actor]);
    await ctx.client.setProp(pawn.actor, "CharacterMovement.GravityScale", 0);
    await ctx.client.setProp(pawn.actor, "CharacterMovement.MovementMode", 5);
    await ctx.client.stepTicks({ ticks: 2 });
  });

  const dino = await ctx.step("spawn_wild_parasaur", async () => {
    const sp = await ctx.client.spawn(PARA_CLASS, { location: [-5000, 0, 22_000] });
    ctx.cleanup(async () => {
      await ctx.client.destroy(sp.actor);
    });
    await ctx.client.setProp(sp.actor, "bPreventStasis", true);
    await ctx.client.setProp(sp.actor, "bPreventHibernation", true);
    await ctx.client.setProp(sp.actor, "CharacterMovement.GravityScale", 0);
    await ctx.client.setProp(sp.actor, "CharacterMovement.MovementMode", 5);
    await ctx.client.setProp(sp.actor, "CharacterMovement.MaxFlySpeed", 0);
    await ctx.client.setProp(sp.actor, "CharacterMovement.MaxWalkSpeed", 0);
    await ctx.client.stepTicks({ ticks: 3 });
    return sp;
  });

  const stats = await ctx.step("knock_out_parasaur", async () => {
    const vals = await ctx.client.getProps<Record<string, number>>(dino.actor, [
      "MyCharacterStatusComponent.BaseCharacterLevel",
      "MyCharacterStatusComponent.MaxStatusValues[2]",
      "MyCharacterStatusComponent.MaxStatusValues[4]",
      "RequiredTameAffinity",
    ]);
    const level = Number(vals["MyCharacterStatusComponent.BaseCharacterLevel"]);
    const maxTorpor = Number(vals["MyCharacterStatusComponent.MaxStatusValues[2]"]);
    const maxFood = Number(vals["MyCharacterStatusComponent.MaxStatusValues[4]"]);
    const reqAffinity = Number(vals["RequiredTameAffinity"]);
    await ctx.client.setProp(dino.actor, "MyCharacterStatusComponent.CurrentStatusValues[2]", maxTorpor);
    await ctx.client.callUFunc(dino.actor, "SetSleeping", [true]);
    await ctx.client.stepTicks({ seconds: 0.6 });
    const sleeping = Boolean(await ctx.client.getProp(dino.actor, "bIsSleeping"));
    if (!sleeping) throw new Error("Parasaur did not enter sleeping state after SetSleeping(true)");
    return { level, maxTorpor, maxFood, reqAffinity };
  });

  // Measure live sleeping food & torpor drain aligned to TickStatus (~1 s cadence) edges
  // so timer quantization never skews the rate measurement.
  const drain = await ctx.step("measure_sleeping_drain", async () => {
    const sample = async () => {
      const s = await ctx.client.getProps<Record<string, number>>(dino.actor, [
        "MyCharacterStatusComponent.CurrentStatusValues[4]",
        "MyCharacterStatusComponent.CurrentStatusValues[2]",
      ]);
      const t = (await ctx.client.ping()).world_time_s;
      return {
        food: Number(s["MyCharacterStatusComponent.CurrentStatusValues[4]"]),
        torp: Number(s["MyCharacterStatusComponent.CurrentStatusValues[2]"]),
        t,
      };
    };
    const waitForStatusTick = async () => {
      const base = await sample();
      for (let i = 0; i < 20; i++) {
        const cur = await sample();
        if (cur.food !== base.food || cur.torp !== base.torp) return cur;
      }
      return sample();
    };
    const a = await waitForStatusTick();
    const stepRes = await ctx.client.stepTicks({ seconds: 10.0 });
    const b = await waitForStatusTick();
    const dt = b.t - a.t;
    if (dt <= 0) throw new Error(`non-positive world dt=${dt}`);
    return {
      dtSec: Math.round(dt * 1000) / 1000,
      ticks: stepRes.ticks_elapsed,
      foodDrainPerSec: (a.food - b.food) / dt,
      torporDrainPerSec: (a.torp - b.torp) / dt,
    };
  });

  // Pre-starve by 120 food, assign TamingTeamID (like a player placing food in its inventory),
  // and give Mejoberries so real `APrimalDinoCharacter::ServerSleepingTick` feeds it.
  const feeding = await ctx.step("feed_mejoberries_and_measure_affinity", async () => {
    await ctx.client.setProp(dino.actor, "TamingTeamID", 50_001);
    await ctx.client.setProp(dino.actor, "MyCharacterStatusComponent.CurrentStatusValues[4]", Math.max(10, stats.maxFood - 120));
    const berries = await ctx.client.giveItem(dino.actor, MEJO_CLASS, { quantity: 20 });
    await ctx.client.stepTicks({ seconds: 4.5 });
    const aff = Number(await ctx.client.getProp(dino.actor, "CurrentTameAffinity"));
    let remaining = 0;
    try {
      remaining = Number(await ctx.client.getProp(berries.item, "ItemQuantity"));
    } catch {
      remaining = 0;
    }
    const bites = Math.max(0, 20 - remaining);
    if (bites <= 0) throw new Error(`dino ate 0 berries during 4.5s sleeping tick (TameAffinity=${aff})`);
    return { bites, tameAffinity: aff, affinityPerBite: aff / bites };
  });

  // Compare against Tier-0 `openark sim tame` (`simulateTaming`).
  const simCheck = await ctx.step("compare_against_tier0_sim_tame", async () => {
    const localContent = findLocalContentDir(ctx.contentDir);
    const { dino: dinoSpec, food: foodSpec } = localContent
      ? {
          dino: extractDinoSpec(resolveDinoAlias("para"), localContent),
          food: extractFoodSpec(resolveFoodAlias("mejoberry"), localContent),
        }
      : await buildSpecFromServerCdo(ctx, dino.actor);
    const sim = simulateTaming({
      dino: dinoSpec,
      food: foodSpec,
      level: stats.level,
      settings,
    });
    const foodErrPct = relErrPct(drain.foodDrainPerSec, sim.foodDrainPerSec);
    const torpErrPct = relErrPct(drain.torporDrainPerSec, sim.torporDrainPerSec);
    const maxTorpErrPct = relErrPct(stats.maxTorpor, sim.torporMax);
    const reqAffErrPct = relErrPct(stats.reqAffinity, sim.requiredAffinity);
    const affBiteErrPct = relErrPct(feeding.affinityPerBite, sim.affinityPerBite);
    const maxErrPct = Math.max(foodErrPct, torpErrPct, maxTorpErrPct, reqAffErrPct, affBiteErrPct);
    return {
      source: localContent ? `local uassets (${localContent})` : "server CDO",
      sim,
      errorsPct: {
        foodDrain: Math.round(foodErrPct * 1000) / 1000,
        torporDrain: Math.round(torpErrPct * 1000) / 1000,
        torporMax: Math.round(maxTorpErrPct * 1000) / 1000,
        requiredAffinity: Math.round(reqAffErrPct * 1000) / 1000,
        affinityPerBite: Math.round(affBiteErrPct * 1000) / 1000,
        max: Math.round(maxErrPct * 1000) / 1000,
      },
    };
  });

  const pass = simCheck.errorsPct.max <= 1.0;
  return {
    name: `taming (Para Lv${stats.level} + Mejoberry vs openark sim tame <= 1%)`,
    pass,
    metrics: {
      level: stats.level,
      settings,
      specSource: simCheck.source,
      live: {
        foodDrainPerSec: Math.round(drain.foodDrainPerSec * 10000) / 10000,
        torporDrainPerSec: Math.round(drain.torporDrainPerSec * 10000) / 10000,
        torporMax: Math.round(stats.maxTorpor * 10) / 10,
        requiredAffinity: Math.round(stats.reqAffinity * 10) / 10,
        bitesEaten: feeding.bites,
        affinityPerBite: Math.round(feeding.affinityPerBite * 100) / 100,
      },
      simTame: {
        foodDrainPerSec: Math.round(simCheck.sim.foodDrainPerSec * 10000) / 10000,
        torporDrainPerSec: Math.round(simCheck.sim.torporDrainPerSec * 10000) / 10000,
        torporMax: Math.round(simCheck.sim.torporMax * 10) / 10,
        requiredAffinity: Math.round(simCheck.sim.requiredAffinity * 10) / 10,
        affinityPerBite: Math.round(simCheck.sim.affinityPerBite * 100) / 100,
      },
      errorsPct: simCheck.errorsPct,
    },
    notes: [`Max error vs openark sim tame: ${simCheck.errorsPct.max}% (gate <= 1.0%)`],
  };
}

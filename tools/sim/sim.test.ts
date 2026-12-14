import { describe, expect, test } from "bun:test";
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { buildBlueprintUasset } from "../../ark-render/tools/mod/uasset.ts";
import { findCdoAndClass, mergeProps, parseExportProperties, parsePackage, resolveCdoChain } from "./uasset-props.ts";
import {
  DEFAULT_STOCK_SETTINGS,
  LIVE_ISLAND_SETTINGS,
  type DinoTamingSpec,
  type FoodItemSpec,
  calibrateAgainstLiveLog,
  parseLiveTameLog,
  parseSettingsKv,
  simulateTaming,
} from "./taming.ts";
import { type SupplyCrateSpec, simulateSupplyCrate } from "./supply-crates.ts";

describe("uasset-props", () => {
  test("round-trips a cooked UE4.5 Blueprint CDO and merges SuperStruct inheritance", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "openark-sim-uasset-"));
    try {
      mkdirSync(path.join(dir, "Test"), { recursive: true });
      const baseBuf = buildBlueprintUasset({
        packagePath: "/Game/Test/Dino_Base",
        assetName: "Dino_Base",
        parent: { packagePath: "/Script/ShooterGame", objectName: "PrimalDinoCharacter" },
        properties: {
          RequiredTameAffinity: { type: "float", value: 1000 },
          RequiredTameAffinityPerBaseLevel: { type: "float", value: 50 },
          TamingFoodConsumeInterval: { type: "float", value: 1.4 },
          bCanBeTamed: { type: "bool", value: true },
        },
      });
      const childBuf = buildBlueprintUasset({
        packagePath: "/Game/Test/Dino_Para",
        assetName: "Dino_Para",
        parent: { packagePath: "/Game/Test/Dino_Base", objectName: "Dino_Base_C" },
        properties: {
          RequiredTameAffinity: { type: "float", value: 1500 },
          RequiredTameAffinityPerBaseLevel: { type: "float", value: 75 },
          ModName: { type: "str", value: "ParaTest" },
        },
      });
      writeFileSync(path.join(dir, "Test", "Dino_Base.uasset"), baseBuf);
      writeFileSync(path.join(dir, "Test", "Dino_Para.uasset"), childBuf);

      const pkg = parsePackage(childBuf);
      const { cdo } = findCdoAndClass(pkg);
      expect(cdo?.objectName).toBe("Default__Dino_Para_C");
      expect(parseExportProperties(pkg, cdo!).RequiredTameAffinity).toBe(1500);

      const resolved = resolveCdoChain("/Game/Test/Dino_Para", dir);
      expect(resolved.chain).toEqual(["Dino_Base_C", "Dino_Para_C"]);
      expect(resolved.pkgChain.length).toBe(2);
      expect(resolved.properties.RequiredTameAffinity).toBe(1500);
      expect(resolved.properties.RequiredTameAffinityPerBaseLevel).toBe(75);
      expect(resolved.properties.TamingFoodConsumeInterval).toBeCloseTo(1.4, 4);
      expect(resolved.properties.bCanBeTamed).toBe(true);
      expect(resolved.properties.ModName).toBe("ParaTest");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  test("mergeProps overlays sparse fixed-size status arrays without clobbering inherited slots", () => {
    const parent = { MaxStatusValues: [1000, null, 725, 150, 1200] };
    const child = { MaxStatusValues: [1575, null, null, null, null] };
    expect(mergeProps(parent, child).MaxStatusValues).toEqual([1575, null, 725, 150, 1200]);
  });
});

describe("taming simulator", () => {
  const paraSpec: DinoTamingSpec = {
    name: "Para",
    blueprintPath: "/Game/PrimalEarth/Dinos/Para/Para_Character_BP",
    dinoSettingsPath: "/Game/PrimalEarth/Dinos/BaseBPs/DinoSettings_Herbivore_Medium_Para",
    statusComponentPath: "/Game/PrimalEarth/CoreBlueprints/DinoCharacterStatusComponent_BP_Para",
    requiredTameAffinity: 1500,
    requiredTameAffinityPerLevel: 75,
    eatIntervalSec: 1.4,
    tameIneffectivenessByAffinity: 20,
    baseFoodConsumptionRate: -0.0019290000200271606,
    proneFoodMult: 864.0055541992188,
    baseMaxFood: 1500,
    baseMaxTorpor: 150,
    torporPerWildLevelFrac: 0.06,
    torporBaseRecovery: -0.1,
    koTorporRecoveryMult: 3.0,
    foods: [
      {
        foodClass: "PrimalItemConsumable_Berry_Mejoberry_C",
        foodPackagePath: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Berry_Mejoberry",
        foodMult: 20,
        affinityMult: 1,
        affinityOverride: 30,
        priority: 1,
      },
      {
        foodClass: "PrimalItemConsumable_Kibble_Base_C",
        foodPackagePath: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base",
        foodMult: 6,
        affinityMult: 1,
        affinityOverride: 60,
        priority: 1,
      },
    ],
    extraFoods: [
      {
        foodClass: "PrimalItemConsumable_Kibble_Base_XSmall_C",
        foodPackagePath: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_XSmall",
        foodMult: 0.888,
        affinityMult: 0,
        affinityOverride: 400,
        priority: 1,
      },
    ],
  };

  const mejoSpec: FoodItemSpec = {
    name: "Berry_Mejoberry",
    blueprintPath: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Berry_Mejoberry",
    inheritanceChain: [
      "PrimalItem_Base_C",
      "PrimalItemConsumable_Berry_Base_C",
      "PrimalItemConsumable_Berry_Mejoberry_C",
    ],
    baseFoodValue: 1.5,
  };

  test("matches binary-verified Parasaur Lv10 stock live capture within 0.2%", () => {
    const sim = simulateTaming({
      dino: paraSpec,
      food: mejoSpec,
      level: 10,
      settings: DEFAULT_STOCK_SETTINGS,
    });
    expect(sim.requiredAffinity).toBe(2250);
    expect(sim.foodPerBite).toBeCloseTo(30, 4);
    expect(sim.affinityPerBite).toBeCloseTo(120, 4);
    expect(sim.bitesNeeded).toBe(19);
    expect(sim.foodDrainPerSec).toBeCloseTo(1.6667, 3);
    expect(sim.torporMax).toBeCloseTo(231.0, 2);
    expect(sim.torporDrainPerSec).toBeCloseTo(0.3763, 3);
    expect(Math.abs(sim.tickSimulatedTimeSec - sim.tameTimeSec)).toBeLessThan(0.2);

    // Calibrate against recorded live ShooterGameServer samples from Stage 69 runA-stock.
    const sampleLog = [
      "SAMPLE name=Para_Character_BP_C_1 lvl=10 aff=0.00 req=2250.00 last_eat=1509.34 interval=1.40 world_t=1509.67 torpor=230.8/231.0 food=1799.6/1800.0",
      "SAMPLE name=Para_Character_BP_C_1 lvl=10 aff=0.00 req=2250.00 last_eat=1509.34 interval=1.40 world_t=1539.41 torpor=219.6/231.0 food=1750.0/1800.0",
      "SAMPLE name=Para_Character_BP_C_1 lvl=10 aff=0.00 req=2250.00 last_eat=1509.34 interval=1.40 world_t=1559.08 torpor=212.2/231.0 food=1717.2/1800.0",
    ].join("\n");
    const cal = calibrateAgainstLiveLog(sim, parseLiveTameLog(sampleLog), 1.0);
    expect(cal.pass).toBe(true);
    expect(cal.foodDrainRelErrorPct!).toBeLessThan(0.2);
    expect(cal.torporDrainRelErrorPct!).toBeLessThan(0.2);
  });

  test("models live Island 15x + 1.3x wild food + starved eat-interval bottleneck", () => {
    const fresh = simulateTaming({ dino: paraSpec, food: mejoSpec, level: 150, settings: LIVE_ISLAND_SETTINGS });
    expect(fresh.requiredAffinity).toBe(12750);
    expect(fresh.affinityPerBite).toBeCloseTo(1800, 4);
    expect(fresh.bitesNeeded).toBe(8);
    expect(fresh.foodDrainPerSec).toBeCloseTo(1.6667 * 1.3, 3);
    expect(fresh.bottleneck).toBe("food_drain");

    const starved = simulateTaming({
      dino: paraSpec,
      food: mejoSpec,
      level: 150,
      settings: LIVE_ISLAND_SETTINGS,
      initialFoodMissing: 400,
    });
    expect(starved.bottleneck).toBe("eat_interval");
    expect(starved.tameTimeSec).toBeCloseTo(8 * 1.4, 2);

    const kibbleSpec: FoodItemSpec = {
      name: "Kibble_Base_XSmall",
      blueprintPath: "/Game/PrimalEarth/CoreBlueprints/Items/Consumables/PrimalItemConsumable_Kibble_Base_XSmall",
      inheritanceChain: [
        "PrimalItem_Base_C",
        "PrimalItemConsumable_Kibble_Base_C",
        "PrimalItemConsumable_Kibble_Base_XSmall_C",
      ],
      baseFoodValue: 16,
    };
    const kib = simulateTaming({ dino: paraSpec, food: kibbleSpec, level: 150, settings: LIVE_ISLAND_SETTINGS });
    expect(kib.foodPerBite).toBeCloseTo(16 * 6 * 0.888, 2);
    expect(kib.affinityPerBite).toBeCloseTo(400 * 15 * 4, 2);
    expect(kib.bitesNeeded).toBe(1);
  });

  test("parses live-settings.kv cleanly", () => {
    const s = parseSettingsKv("TamingSpeedMultiplier=15.0\nDinoCharacterFoodDrainMultiplier=1.0\nWildDinoCharacterFoodDrainMultiplier=1.3\nWildDinoTorporDrainMultiplier=0.8\n");
    expect(s).toEqual(LIVE_ISLAND_SETTINGS);
  });
});

describe("supply crate Monte Carlo simulator", () => {
  const sampleCrate: SupplyCrateSpec = {
    name: "TestCrate",
    blueprintPath: "/Game/Test/Crate",
    minItemSets: 1,
    maxItemSets: 1,
    numItemSetsPower: 1,
    setsWithoutReplacement: true,
    minQualityMult: 1.0,
    maxQualityMult: 1.0,
    requiredLevel: 60,
    itemSets: [
      {
        name: "Weapons",
        weight: 3,
        minNumItems: 1,
        maxNumItems: 1,
        numItemsPower: 1,
        withoutReplacement: true,
        entries: [
          {
            name: "Pike",
            weight: 1,
            items: ["WeaponPike"],
            itemWeights: [1],
            minQuantity: 1,
            maxQuantity: 1,
            quantityPower: 1,
            minQuality: 1.0,
            maxQuality: 2.0,
            qualityPower: 1,
            forceBlueprint: false,
            blueprintChance: 0.25,
            chanceToGive: 1,
          },
        ],
      },
      {
        name: "Saddles",
        weight: 1,
        minNumItems: 1,
        maxNumItems: 1,
        numItemsPower: 1,
        withoutReplacement: true,
        entries: [
          {
            name: "RexSaddle",
            weight: 1,
            items: ["Armor_RexSaddle"],
            itemWeights: [1],
            minQuantity: 1,
            maxQuantity: 1,
            quantityPower: 1,
            minQuality: 2.0,
            maxQuality: 2.0,
            qualityPower: 1,
            forceBlueprint: true,
            blueprintChance: 1.0,
            chanceToGive: 1,
          },
        ],
      },
    ],
  };

  test("converges to exact analytical weights and scales quality by SupplyCrateLootQualityMultiplier", () => {
    const a = simulateSupplyCrate(sampleCrate, { rolls: 20_000, lootQualityMult: 1.0, seed: 42 });
    const b = simulateSupplyCrate(sampleCrate, { rolls: 20_000, lootQualityMult: 1.5, seed: 42 });
    const pikeA = a.items.find((x) => x.item === "WeaponPike")!;
    const saddleA = a.items.find((x) => x.item === "Armor_RexSaddle")!;
    const saddleB = b.items.find((x) => x.item === "Armor_RexSaddle")!;

    expect(pikeA.dropRatePct).toBeGreaterThan(73.5);
    expect(pikeA.dropRatePct).toBeLessThan(76.5);
    expect(pikeA.blueprintRatePct).toBeGreaterThan(23);
    expect(pikeA.blueprintRatePct).toBeLessThan(27);
    expect(saddleA.dropRatePct).toBeGreaterThan(23.5);
    expect(saddleA.dropRatePct).toBeLessThan(26.5);
    expect(saddleA.blueprintRatePct).toBe(100);
    expect(saddleA.avgQuality).toBeCloseTo(2.0, 2);
    expect(saddleB.avgQuality).toBeCloseTo(3.0, 2);
  });
});

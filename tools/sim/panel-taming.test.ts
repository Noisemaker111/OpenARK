import { describe, expect, test } from "bun:test";
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  CREATURES,
  knockoutStats,
  ratesOf,
  simulateCreatureTame,
  tamingSettingsOf,
  tamingStats,
} from "../../ark-render/crates/panel/web/src/lib/arkData.ts";
import {
  LIVE_ISLAND_SETTINGS,
  type ServerTamingSettings,
  type TamingSimResult,
} from "./taming-core.ts";
import {
  PANEL_CREATURES_PATH,
  PANEL_FOODS_PATH,
  generatePanelJson,
  loadCookedExtract,
  loadHandMeta,
} from "./gen-creatures.ts";
import { main as simMain } from "./sim.ts";

const REPO_ROOT = fileURLToPath(new URL("../../", import.meta.url));

/** Captures stdout JSON from `openark sim tame --json` in-process (same CLI path as subprocess). */
async function runSimTame(args: string[]): Promise<TamingSimResult> {
  const chunks: string[] = [];
  const origLog = console.log;
  console.log = (...a: unknown[]) => chunks.push(a.map(String).join(" "));
  try {
    const code = await simMain(["tame", ...args, "--json"]);
    expect(code).toBe(0);
  } finally {
    console.log = origLog;
  }
  const parsed = JSON.parse(chunks.join("\n")) as { result: TamingSimResult };
  return parsed.result;
}

describe("panel taming truth (shared simulateTaming + generated creatures.json)", () => {
  const SIX_DINOS = [
    { panel: "Parasaur", cli: "para", stapleCli: "mejoberry", staplePanel: "Berry_Mejoberry", kibbleCli: "kibble_basic", kibblePanel: "Kibble_Base_XSmall" },
    { panel: "Rex", cli: "rex", stapleCli: "rawmeat", staplePanel: "RawMeat", kibbleCli: "kibble_exceptional", kibblePanel: "Kibble_Base_XLarge" },
    { panel: "Raptor", cli: "raptor", stapleCli: "rawmeat", staplePanel: "RawMeat", kibbleCli: "kibble_simple", kibblePanel: "Kibble_Base_Small" },
    { panel: "Argentavis", cli: "argent", stapleCli: "rawmeat", staplePanel: "RawMeat", kibbleCli: "kibble_superior", kibblePanel: "Kibble_Base_Large" },
    { panel: "Triceratops", cli: "trike", stapleCli: "mejoberry", staplePanel: "Berry_Mejoberry", kibbleCli: "kibble_simple", kibblePanel: "Kibble_Base_Small" },
    { panel: "Ankylosaurus", cli: "ankylo", stapleCli: "mejoberry", staplePanel: "Berry_Mejoberry", kibbleCli: "kibble_regular", kibblePanel: "Kibble_Base_Medium" },
  ] as const;

  const MULTS = [1, 5, 15, 30] as const;

  test("6 dinos x 4 multipliers match `openark sim tame` output exactly (preferred kibble & staple food)", async () => {
    for (const d of SIX_DINOS) {
      const creature = CREATURES.find((c) => c.name === d.panel);
      expect(creature).toBeDefined();

      for (const mult of MULTS) {
        const settings: ServerTamingSettings = {
          ...LIVE_ISLAND_SETTINGS,
          tamingSpeedMultiplier: mult,
        };
        const panelSummary = tamingStats(creature!, 150, settings);
        expect(panelSummary.preferred).not.toBeNull();
        expect(panelSummary.preferred!.food.name).toBe(d.kibblePanel);

        // Compare panel's preferred kibble against `openark sim tame` CLI.
        const simKib = await runSimTame([
          "--dino", d.cli,
          "--food", d.kibbleCli,
          "--level", "150",
          "--taming-mult", String(mult),
          "--food-mult", String(settings.dinoFoodDrainMultiplier),
          "--wild-food-mult", String(settings.wildDinoFoodDrainMultiplier),
          "--wild-torpor-mult", String(settings.wildDinoTorporDrainMultiplier),
        ]);
        const pKib = panelSummary.preferred!.sim;
        expect(panelSummary.preferred!.count).toBe(simKib.bitesNeeded);
        expect(panelSummary.preferred!.minutes).toBe(simKib.tameTimeSec / 60);
        expect(panelSummary.preferred!.narcotics).toBe(simKib.minNarcotics);
        expect(pKib.requiredAffinity).toBe(simKib.requiredAffinity);
        expect(pKib.foodPerBite).toBe(simKib.foodPerBite);
        expect(pKib.affinityPerBite).toBe(simKib.affinityPerBite);
        expect(pKib.foodDrainPerSec).toBe(simKib.foodDrainPerSec);
        expect(pKib.torporMax).toBe(simKib.torporMax);
        expect(pKib.torporDrainPerSec).toBe(simKib.torporDrainPerSec);
        expect(pKib.effectiveness).toBe(simKib.effectiveness);
        expect(pKib.bonusLevels).toBe(simKib.bonusLevels);
        expect(pKib.finalLevel).toBe(simKib.finalLevel);

        // Compare panel's staple food (Mejoberry / Raw Meat) against `openark sim tame` CLI.
        const simStaple = await runSimTame([
          "--dino", d.cli,
          "--food", d.stapleCli,
          "--level", "150",
          "--taming-mult", String(mult),
          "--food-mult", String(settings.dinoFoodDrainMultiplier),
          "--wild-food-mult", String(settings.wildDinoFoodDrainMultiplier),
          "--wild-torpor-mult", String(settings.wildDinoTorporDrainMultiplier),
        ]);
        const pStaple = simulateCreatureTame(creature!, d.staplePanel, 150, settings);
        expect(pStaple.bitesNeeded).toBe(simStaple.bitesNeeded);
        expect(pStaple.tameTimeSec).toBe(simStaple.tameTimeSec);
        expect(pStaple.foodPerBite).toBe(simStaple.foodPerBite);
        expect(pStaple.affinityPerBite).toBe(simStaple.affinityPerBite);
        expect(pStaple.foodDrainPerSec).toBe(simStaple.foodDrainPerSec);
        expect(pStaple.torporMax).toBe(simStaple.torporMax);
        expect(pStaple.torporDrainPerSec).toBe(simStaple.torporDrainPerSec);
        expect(pStaple.minNarcotics).toBe(simStaple.minNarcotics);
        expect(panelSummary.staple?.food.name).toBe(d.staplePanel);
        expect(panelSummary.staple?.count).toBe(simStaple.bitesNeeded);
        expect(panelSummary.staple?.minutes).toBe(simStaple.tameTimeSec / 60);

        // Knockout torpor matches simulator's torporMax.
        expect(knockoutStats(creature!, 150).torpor).toBe(Math.round(simStaple.torporMax));
      }
    }
  });

  test("real subprocess `openark sim tame --json` matches panel Parasaur Lv150 Mejoberry at TheIsland settings", () => {
    const r = spawnSync(
      process.execPath,
      [path.join(REPO_ROOT, "tools/openark.ts"), "sim", "tame", "--dino", "para", "--food", "mejoberry", "--level", "150", "--json"],
      { cwd: REPO_ROOT, encoding: "utf8" },
    );
    expect(r.status).toBe(0);
    const cli = (JSON.parse(r.stdout) as { result: TamingSimResult }).result;
    const para = CREATURES.find((c) => c.name === "Parasaur")!;
    const panel = simulateCreatureTame(para, "Berry_Mejoberry", 150, LIVE_ISLAND_SETTINGS);
    expect(panel.bitesNeeded).toBe(cli.bitesNeeded);
    expect(panel.tameTimeSec).toBe(cli.tameTimeSec);
    expect(panel.foodDrainPerSec).toBe(cli.foodDrainPerSec);
    expect(panel.torporDrainPerSec).toBe(cli.torporDrainPerSec);
    expect(panel.minNarcotics).toBe(cli.minNarcotics);
    expect(panel.foodDrainPerSec).toBeCloseTo(1.6667 * 1.3, 3);
    expect(panel.bitesNeeded).toBe(8);
    expect(panel.tameTimeSec).toBeCloseTo(110.8, 0);
  });

  test("creatures.json and foods.json match generated output byte-for-byte (fails if hand-edited)", () => {
    const generated = generatePanelJson(loadCookedExtract(), loadHandMeta());
    const diskCreatures = readFileSync(PANEL_CREATURES_PATH, "utf8");
    const diskFoods = readFileSync(PANEL_FOODS_PATH, "utf8");
    expect(diskCreatures).toBe(generated.creaturesJson);
    expect(diskFoods).toBe(generated.foodsJson);

    // Prove a hand edit (e.g. tampering Parasaur foodPS back to 0.4167) is caught immediately.
    const tampered = diskCreatures.replace('"foodPS":1.6667', '"foodPS":0.4167');
    expect(tampered).not.toBe(generated.creaturesJson);
  });

  test("all 184 creatures have cooked taming truth, marked handFields, and simulate cleanly without NaN", () => {
    expect(CREATURES.length).toBe(184);
    const FORBIDDEN_HAND_FIELDS = new Set([
      "aff0", "affPL", "foodPS", "torporPS", "torpor", "torporWild", "headMult", "taming", "diet", "hp", "hpWild", "weight",
    ]);
    for (const c of CREATURES) {
      expect(c.blueprintPath.startsWith("/Game/")).toBe(true);
      expect(c.hp).toBeGreaterThan(0);
      expect(c.torpor).toBeGreaterThan(0);
      expect(c.foodPS).toBeGreaterThanOrEqual(0);
      if (c.violent || c.passive) expect(c.foodPS).toBeGreaterThan(0);
      expect(c.torporPS).toBeGreaterThanOrEqual(0);
      expect(Array.isArray(c.handFields)).toBe(true);
      for (const hf of c.handFields) {
        expect(FORBIDDEN_HAND_FIELDS.has(hf)).toBe(false);
      }

      const ko = knockoutStats(c, 150);
      expect(Number.isFinite(ko.torpor) && ko.torpor > 0).toBe(true);
      expect(Number.isFinite(ko.darts) && ko.darts > 0).toBe(true);

      const tame = tamingStats(c, 150, LIVE_ISLAND_SETTINGS);
      expect(Number.isFinite(tame.kibbleMin)).toBe(true);
      expect(Number.isFinite(tame.minNarc)).toBe(true);
      expect(Number.isFinite(tame.maxNarc)).toBe(true);
    }
  });

  test("ratesOf reads WildDinoCharacterFoodDrainMultiplier & WildDinoTorporDrainMultiplier and feeds simulateTaming", () => {
    const islandVals: Record<string, number> = {
      TamingSpeedMultiplier: 15,
      DinoCharacterFoodDrainMultiplier: 1.0,
      WildDinoCharacterFoodDrainMultiplier: 1.3,
      WildDinoTorporDrainMultiplier: 0.8,
      OverrideOfficialDifficulty: 5,
      DifficultyOffset: 1,
    };
    const r = ratesOf((k, d) => islandVals[k] ?? d, () => false);
    expect(r.wildDinoFood).toBe(1.3);
    expect(r.wildDinoTorpor).toBe(0.8);
    expect(tamingSettingsOf(r)).toEqual(LIVE_ISLAND_SETTINGS);

    // Changing wildDinoFood from 1.0 -> 2.0 must cut food-drain-limited tame time in half.
    const rex = CREATURES.find((c) => c.name === "Rex")!;
    const t1 = tamingStats(rex, 150, { ...LIVE_ISLAND_SETTINGS, wildDinoFoodDrainMultiplier: 1.0 });
    const t2 = tamingStats(rex, 150, { ...LIVE_ISLAND_SETTINGS, wildDinoFoodDrainMultiplier: 2.0 });
    expect(t2.kibbleMin).toBeCloseTo(t1.kibbleMin / 2, 4);

    // Raw Mutton uses cooked GlobalTameAffinityMultiplier (1.25x Raw Prime Meat: 187.5 vs 150).
    const prime = simulateCreatureTame(rex, "RawPrimeMeat", 150, LIVE_ISLAND_SETTINGS);
    const mutton = simulateCreatureTame(rex, "RawMutton", 150, LIVE_ISLAND_SETTINGS);
    expect(mutton.affinityPerBite).toBeCloseTo(prime.affinityPerBite * 1.25, 4);
  });
});

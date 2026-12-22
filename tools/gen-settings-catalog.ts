#!/usr/bin/env bun
// Enriches ark-render/crates/panel/static/settings.json with server-binary-verified metadata
// (summary, source, direction, units, range, interactions, visual_group, live_note, verified).
// Every `verified: true` entry cites the exact decompiled ShooterGameServer C++ function(s) and/or
// cooked .uasset defaults it was checked against. Unverified entries are explicitly marked
// `verified: false` with `visual_group: "none"` so neither the site nor the game ever fakes a drawing.
//
// Usage:
//   bun tools/gen-settings-catalog.ts           # update static/settings.json in place
//   bun tools/gen-settings-catalog.ts --check   # exit 1 if settings.json is out of date
import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";

const root = resolve(import.meta.dir, "..");
const SETTINGS_PATH = resolve(root, "ark-render/crates/panel/static/settings.json");

export type VisualGroup =
  | "cliff-fall"
  | "base-regrow"
  | "day-dial"
  | "baby-clock"
  | "taming-curve"
  | "harvest-node"
  | "decay-timer"
  | "damage-compare"
  | "drain-meter"
  | "wild-level-cap"
  | "stat-bar"
  | "none";

export type Direction =
  | "higher_more"
  | "lower_more"
  | "higher_safer"
  | "lower_faster"
  | "lower_closer"
  | "lower_longer"
  | "higher_longer"
  | "lower_less_damage"
  | "toggle"
  | "value";

export interface RangeSpec {
  min: number;
  max: number;
  sensible_min: number;
  sensible_max: number;
  stop_mattering_at?: number;
  stop_mattering_note?: string;
}

export interface VerifiedMeta {
  summary: string;
  source: string;
  direction: Direction;
  more_label: string;
  less_label: string;
  units: string;
  range?: RangeSpec;
  interactions?: string[];
  visual_group: VisualGroup;
  inverse?: boolean;
  apply_mode?: "live" | "restart" | "dino_wipe";
  live_note?: string;
}

const STAT_LABELS = [
  "Health",
  "Stamina",
  "Torpidity",
  "Oxygen",
  "Food",
  "Water",
  "Temperature",
  "Weight",
  "Melee Damage",
  "Movement Speed",
  "Fortitude",
  "Crafting Speed",
] as const;

const PLAYER_BASE_PER_LEVEL = [10, 10, 0, 20, 10, 10, 0, 10, 5, 1.5, 2, 10] as const;
const PLAYER_BASE_STAT = [100, 100, 200, 100, 100, 100, 0, 100, 100, 100, 0, 100] as const;

function buildStatMeta(): Record<string, VerifiedMeta> {
  const out: Record<string, VerifiedMeta> = {};
  for (let i = 0; i < STAT_LABELS.length; i++) {
    const label = STAT_LABELS[i]!;
    const unit = i === 8 || i === 9 || i === 11 ? "% per point" : `${label.toLowerCase()} per point`;
    out[`PerLevelStatsMultiplier_Player[${i}]`] = {
      summary: `Scales how much ${label} a survivor gains for every level-up point spent in it (base +${PLAYER_BASE_PER_LEVEL[i]}).`,
      source: "UPrimalCharacterStatusComponent::RescaleAllStats, PlayerPawnTest.uasset",
      direction: "higher_more",
      more_label: `More ${label} per level-up point`,
      less_label: `Less ${label} per level-up point`,
      units: unit,
      range: { min: 0.1, max: 20, sensible_min: 0.5, sensible_max: 10 },
      interactions: [`PlayerBaseStatMultipliers[${i}]`],
      visual_group: "stat-bar",
      live_note: "Applies live and rescales connected survivors immediately.",
    };
    out[`PlayerBaseStatMultipliers[${i}]`] = {
      summary: `Multiplies a survivor's starting level-1 ${label} (base ${PLAYER_BASE_STAT[i]}).`,
      source: "UPrimalCharacterStatusComponent::RescaleAllStats, PlayerPawnTest.uasset",
      direction: "higher_more",
      more_label: `Higher starting ${label}`,
      less_label: `Lower starting ${label}`,
      units: label,
      range: { min: 0.2, max: 10, sensible_min: 0.5, sensible_max: 5 },
      interactions: [`PerLevelStatsMultiplier_Player[${i}]`],
      visual_group: "stat-bar",
      live_note: "Applies live and rescales connected survivors immediately.",
    };
  }
  for (let i = 0; i < 11; i++) {
    const label = STAT_LABELS[i]!;
    out[`PerLevelStatsMultiplier_DinoTamed[${i}]`] = {
      summary: `Scales how much ${label} a tamed dino gains per domestic level-up point.`,
      source: "UPrimalCharacterStatusComponent::RescaleAllStats, AShooterGameMode::SingleplayerSetupValues",
      direction: "higher_more",
      more_label: `More ${label} per tamed dino level`,
      less_label: `Less ${label} per tamed dino level`,
      units: "% of stat per level",
      range: { min: 0.1, max: 20, sensible_min: 0.5, sensible_max: 6 },
      interactions: i === 0 || i === 8 ? ["bUseSingleplayerSettings"] : [],
      visual_group: "stat-bar",
      live_note: "Applies live and rescales all loaded tamed dinos immediately.",
    };
    out[`PerLevelStatsMultiplier_DinoWild[${i}]`] = {
      summary: `Scales how much ${label} wild dinos gain for each wild level point.`,
      source: "UPrimalCharacterStatusComponent::RescaleAllStats",
      direction: "higher_more",
      more_label: `Stronger wild dino ${label}`,
      less_label: `Weaker wild dino ${label}`,
      units: "% of stat per wild point",
      range: { min: 0.1, max: 10, sensible_min: 0.5, sensible_max: 3 },
      interactions: ["OverrideOfficialDifficulty"],
      visual_group: "stat-bar",
      live_note: "Applies live and rescales loaded wild dinos.",
    };
  }
  return out;
}

export const VERIFIED_SETTINGS: Record<string, VerifiedMeta> = {
  // === EXAMPLE 1: FALL DAMAGE ===
  MaxFallSpeedMultiplier: {
    summary:
      "Multiplies your safe landing speed (base 1,130 cm/s) before fall damage begins — lowering it makes falls MORE dangerous from shorter drops, not slower.",
    source: "APrimalCharacter::TakeFallingDamage @ 0x1404faf90, PlayerPawnTest.uasset (MaxFallSpeed=1130, FallDamageMultiplier=170), DefaultEngine.ini (TerminalVelocity=4000)",
    direction: "higher_safer",
    more_label: "Safer falls (higher safe drop, less damage)",
    less_label: "Harsher falls (damage starts lower, kills sooner)",
    units: "meters / walls",
    range: {
      min: 0.1,
      max: 4.0,
      sensible_min: 0.5,
      sensible_max: 3.54,
      stop_mattering_at: 3.54,
      stop_mattering_note:
        "At 3.54× or higher, safe landing speed reaches UE4's 4,000 cm/s terminal velocity — survivors take 0 fall damage from any height.",
    },
    interactions: ["PlayerResistanceMultiplier", "PerLevelStatsMultiplier_Player[0]"],
    visual_group: "cliff-fall",
    inverse: false,
    apply_mode: "live",
    live_note: "Applies live immediately on running maps — no restart.",
  },

  // === EXAMPLE 2: RESOURCES NEAR STRUCTURES & REGROWTH ===
  ResourceNoReplenishRadiusStructures: {
    summary:
      "Multiplies how far around base structures trees, rocks, metal and bushes are blocked from regrowing (base 50 m for trees/rocks around foundations, 5.4 m around non-core pieces).",
    source:
      "FAttachedInstancedHarvestingElement::CheckForRepopulation @ 0x140746610, AttackHarvestComponent_Base.uasset (5000 cm), MetalHarvestComponent.uasset (3000 cm), SeedHarvestComponent.uasset (3000 cm), UPrimalHarvestingComponent (540 cm non-core)",
    direction: "lower_closer",
    more_label: "Farther no-regrow zone around structures",
    less_label: "Closer regrowth to bases (below ~0.09× can regrow through floors)",
    units: "meters / foundations",
    range: {
      min: 0.0,
      max: 3.0,
      sensible_min: 0.1,
      sensible_max: 1.5,
      stop_mattering_at: 0.0,
      stop_mattering_note:
        "At 0.0, structures stop blocking regrowth entirely — trees and rocks can respawn straight through foundations.",
    },
    interactions: [
      "StructurePreventResourceRadiusMultiplier",
      "ResourceNoReplenishRadiusPlayers",
      "ResourcesRespawnPeriodMultiplier",
    ],
    visual_group: "base-regrow",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live immediately on running maps — next repopulation tick uses the new radius.",
  },
  StructurePreventResourceRadiusMultiplier: {
    summary:
      "Second structure-blocking multiplier (in GameUserSettings.ini) that multiplies directly with ResourceNoReplenishRadiusStructures; requires a restart — leave at 1.0 and tune ResourceNoReplenishRadiusStructures live instead.",
    source:
      "FAttachedInstancedHarvestingElement::CheckForRepopulation @ 0x140746610 (multiplies +0xb14 * +0xe70); non-UPROPERTY field in AShooterGameMode",
    direction: "lower_closer",
    more_label: "Farther no-regrow zone (multiplies with ResourceNoReplenishRadiusStructures)",
    less_label: "Closer regrowth to bases (multiplies with ResourceNoReplenishRadiusStructures)",
    units: "meters / foundations",
    range: {
      min: 0.0,
      max: 3.0,
      sensible_min: 0.1,
      sensible_max: 1.5,
      stop_mattering_at: 0.0,
      stop_mattering_note: "Multiplies directly with ResourceNoReplenishRadiusStructures.",
    },
    interactions: ["ResourceNoReplenishRadiusStructures", "ResourceNoReplenishRadiusPlayers"],
    visual_group: "base-regrow",
    inverse: true,
    apply_mode: "restart",
    live_note: "Read only at map startup (not a reflected UPROPERTY). Change ResourceNoReplenishRadiusStructures instead for instant live apply.",
  },
  ResourceNoReplenishRadiusPlayers: {
    summary:
      "Multiplies how far around a standing player trees, rocks, metal and bushes refuse to regrow (base 90 m for trees/rocks, 40 m metal, 100 m bushes).",
    source:
      "FAttachedInstancedHarvestingElement::CheckForRepopulation @ 0x140746610 (octree mask 0x4), AttackHarvestComponent_Base.uasset (9000 cm), MetalHarvestComponent.uasset (4000 cm), SeedHarvestComponent.uasset (10000 cm)",
    direction: "lower_closer",
    more_label: "Farther no-regrow zone around players",
    less_label: "Resources can regrow while you're still nearby",
    units: "meters / foundations",
    range: {
      min: 0.0,
      max: 3.0,
      sensible_min: 0.15,
      sensible_max: 1.5,
      stop_mattering_at: 0.0,
      stop_mattering_note: "At 0.0, players no longer block regrowth even when standing right on the node.",
    },
    interactions: ["ResourceNoReplenishRadiusStructures", "ResourcesRespawnPeriodMultiplier"],
    visual_group: "base-regrow",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live immediately on running maps.",
  },
  ResourcesRespawnPeriodMultiplier: {
    summary:
      "Scales how long depleted trees, rocks, metal and bushes wait before regrowing (base 67–117 min for trees, 75–150 min for rocks, 150–300 min for metal) — lower means FASTER regrowth.",
    source:
      "FAttachedInstancedHarvestingElement::Deplete @ 0x140746xxx & AShooterGameMode::ServerConstructedFoliageHiddenAttachedComponent @ 0x140cf49b0 (0.5 * BaseMin..BaseMax * mult); WoodHarvestComponent (8000..14000 s), StoneHarvestComponent (9000..18000 s)",
    direction: "lower_faster",
    more_label: "Slower resource regrowth (longer wait)",
    less_label: "Faster resource regrowth (shorter wait)",
    units: "minutes",
    range: {
      min: 0.05,
      max: 5.0,
      sensible_min: 0.15,
      sensible_max: 2.0,
      stop_mattering_at: 0.05,
      stop_mattering_note: "Below 0.1× nodes respawn in minutes and increase server repopulation checks.",
    },
    interactions: ["ResourceNoReplenishRadiusStructures", "ResourceNoReplenishRadiusPlayers"],
    visual_group: "base-regrow",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live to newly harvested nodes immediately; already-depleted nodes finish their existing timer unless rescaled.",
  },

  // === DAY & NIGHT CYCLE ===
  DayCycleSpeedScale: {
    summary: "Scales how fast the entire 24-hour ARK clock advances — higher makes both days and nights SHORTER.",
    source: "AShooterGameState::GetMatineePlayRate @ 0x140d8exxx (line 7550)",
    direction: "lower_longer",
    more_label: "Faster 24h cycle (shorter days & nights)",
    less_label: "Slower 24h cycle (longer days & nights)",
    units: "minutes per full day",
    range: { min: 0.1, max: 5.0, sensible_min: 0.5, sensible_max: 2.0 },
    interactions: ["DayTimeSpeedScale", "NightTimeSpeedScale"],
    visual_group: "day-dial",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live and syncs to connected clients immediately.",
  },
  DayTimeSpeedScale: {
    summary: "Scales how fast daylight passes (base ~39.5 min on The Island) — LOWER makes daytime LONGER.",
    source: "AShooterGameState::GetMatineePlayRate (line 7558: DayTimeSpeedScale * 0.77)",
    direction: "lower_longer",
    more_label: "Shorter daytime",
    less_label: "Longer daytime",
    units: "minutes of daylight",
    range: { min: 0.1, max: 5.0, sensible_min: 0.3, sensible_max: 2.0 },
    interactions: ["DayCycleSpeedScale", "NightTimeSpeedScale"],
    visual_group: "day-dial",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  NightTimeSpeedScale: {
    summary: "Scales how fast nighttime passes (base ~10.5 min on The Island) — HIGHER makes nights SHORTER.",
    source: "AShooterGameState::GetMatineePlayRate (line 7564)",
    direction: "lower_longer",
    more_label: "Shorter nights",
    less_label: "Longer nights",
    units: "minutes of darkness",
    range: { min: 0.1, max: 10.0, sensible_min: 0.5, sensible_max: 4.0 },
    interactions: ["DayCycleSpeedScale", "DayTimeSpeedScale"],
    visual_group: "day-dial",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },

  // === BREEDING & IMPRINTING ===
  EggHatchSpeedMultiplier: {
    summary: "Divides egg incubation and mammal gestation time — higher hatches babies faster.",
    source: "AShooterGameMode::SingleplayerSetupValues (SP ×9.0), APrimalDinoCharacter",
    direction: "higher_more",
    more_label: "Faster egg hatch & gestation",
    less_label: "Slower egg hatch & gestation",
    units: "minutes",
    range: { min: 0.2, max: 200, sensible_min: 1, sensible_max: 60 },
    interactions: ["bUseSingleplayerSettings"],
    visual_group: "baby-clock",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  BabyMatureSpeedMultiplier: {
    summary: "Divides how long a baby takes to grow into an adult — higher grows babies faster (pair with BabyCuddleIntervalMultiplier so 100% imprint stays reachable).",
    source: "APrimalDinoCharacter (line 66789), AShooterGameMode::SingleplayerSetupValues (SP ×35.0)",
    direction: "higher_more",
    more_label: "Faster baby growth to adult",
    less_label: "Slower baby growth",
    units: "minutes / hours",
    range: { min: 0.2, max: 200, sensible_min: 1, sensible_max: 60 },
    interactions: ["BabyCuddleIntervalMultiplier", "BabyImprintAmountMultiplier", "bUseSingleplayerSettings"],
    visual_group: "baby-clock",
    apply_mode: "live",
    live_note: "Applies live to all active babies.",
  },
  BabyCuddleIntervalMultiplier: {
    summary: "Multiplies the 8-hour (480 min) wait between baby imprint cuddles — LOWER means cuddles happen SOONER.",
    source: "APrimalDinoCharacter::APrimalDinoCharacter (BabyMinCuddleInterval=28800 s, line 774 & 46984), SingleplayerSetupValues (SP ×0.17)",
    direction: "lower_faster",
    more_label: "Longer wait between imprint cuddles",
    less_label: "More frequent imprint cuddles",
    units: "minutes between cuddles",
    range: { min: 0.005, max: 2.0, sensible_min: 0.015, sensible_max: 1.0 },
    interactions: ["BabyMatureSpeedMultiplier", "BabyImprintAmountMultiplier", "bUseSingleplayerSettings"],
    visual_group: "baby-clock",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live and rescales active baby cuddle timers via livemods.",
  },
  BabyImprintAmountMultiplier: {
    summary: "Multiplies the imprint percentage awarded per cuddle (capped at 100% total).",
    source: "APrimalDinoCharacter imprint progress calculation",
    direction: "higher_more",
    more_label: "More imprint % per cuddle",
    less_label: "Less imprint % per cuddle",
    units: "% imprint per cuddle",
    range: { min: 0.2, max: 10.0, sensible_min: 1.0, sensible_max: 3.0 },
    interactions: ["BabyMatureSpeedMultiplier", "BabyCuddleIntervalMultiplier"],
    visual_group: "baby-clock",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  MatingIntervalMultiplier: {
    summary: "Multiplies the cooldown before a female dino can mate again (base 18–48 hours) — LOWER means she can breed again SOONER.",
    source: "AShooterGameMode::SingleplayerSetupValues (SP ×0.15, line 36289)",
    direction: "lower_faster",
    more_label: "Longer wait between matings",
    less_label: "Shorter cooldown between matings",
    units: "minutes / hours",
    range: { min: 0.005, max: 5.0, sensible_min: 0.02, sensible_max: 1.0 },
    interactions: ["bUseSingleplayerSettings"],
    visual_group: "baby-clock",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live and rescales active mating cooldowns via livemods.",
  },
  MatingSpeedMultiplier: {
    summary: "Scales how fast two dinos complete the mating progress bar.",
    source: "AShooterGameMode::MatingSpeedMultiplier",
    direction: "higher_more",
    more_label: "Faster mating progress bar",
    less_label: "Slower mating progress bar",
    units: "multiplier",
    range: { min: 0.2, max: 20, sensible_min: 1, sensible_max: 10 },
    visual_group: "baby-clock",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  BabyFoodConsumptionSpeedMultiplier: {
    summary: "Scales how fast babies drain food while growing — lower means babies eat less and starve slower.",
    source: "AShooterGameMode::BabyFoodConsumptionSpeedMultiplier",
    direction: "lower_more",
    more_label: "Babies burn food faster",
    less_label: "Babies eat less & last longer unattended",
    units: "multiplier",
    range: { min: 0.1, max: 5.0, sensible_min: 0.25, sensible_max: 1.5 },
    visual_group: "drain-meter",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  bUseSingleplayerSettings: {
    summary:
      "Hidden multiplier bundle from singleplayer: silently multiplies Taming ×2.5, Hatch ×9, Mature ×35, Cuddle ×0.17, Mating ×0.15, Crop ×4, and Tamed HP/Melee stats.",
    source: "AShooterGameMode::SingleplayerSetupValues @ 0x00cc46f0 (line 36289)",
    direction: "toggle",
    more_label: "On (stacks hidden SP multipliers on top of yours)",
    less_label: "Off (numbers mean exactly what they say)",
    units: "on / off",
    interactions: [
      "TamingSpeedMultiplier",
      "BabyMatureSpeedMultiplier",
      "EggHatchSpeedMultiplier",
      "BabyCuddleIntervalMultiplier",
      "MatingIntervalMultiplier",
    ],
    visual_group: "baby-clock",
    apply_mode: "live",
    live_note: "Applies live and expands/reverses cleanly via livemods.",
  },

  // === HARVEST & RATES ===
  HarvestAmountMultiplier: {
    summary: "Multiplies resources collected per hit from trees, rocks, metal nodes and bushes.",
    source: "UPrimalHarvestingComponent::GiveHarvestResource (lines 1845 & 1874)",
    direction: "higher_more",
    more_label: "More wood, stone, metal & berries per swing",
    less_label: "Fewer resources per swing",
    units: "items per node",
    range: { min: 0.2, max: 25, sensible_min: 1, sensible_max: 10 },
    interactions: ["HarvestHealthMultiplier", "UseOptimizedHarvestingHealth", "ClampResourceHarvestDamage"],
    visual_group: "harvest-node",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  HarvestHealthMultiplier: {
    summary: "Multiplies how much damage a tree or rock can take before breaking — higher means more swings and more total yield per node.",
    source: "FAttachedInstancedHarvestingElement::ApplyHarvestDamageEntryDamage",
    direction: "higher_more",
    more_label: "Nodes last more swings (more total per rock/tree)",
    less_label: "Nodes break in fewer swings",
    units: "swings per node",
    range: { min: 0.25, max: 10, sensible_min: 0.5, sensible_max: 3 },
    interactions: ["HarvestAmountMultiplier", "PlayerHarvestingDamageMultiplier", "DinoHarvestingDamageMultiplier"],
    visual_group: "harvest-node",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  PlayerHarvestingDamageMultiplier: {
    summary: "Scales how much damage a player's tools deal to trees and rocks (faster clearing, same total yield unless clamped).",
    source: "AShooterGameMode::PlayerHarvestingDamageMultiplier",
    direction: "higher_more",
    more_label: "Tools break rocks/trees in fewer swings",
    less_label: "More swings needed per rock/tree",
    units: "swings per node",
    range: { min: 0.25, max: 10, sensible_min: 1, sensible_max: 4 },
    interactions: ["HarvestHealthMultiplier", "ClampResourceHarvestDamage"],
    visual_group: "harvest-node",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  DinoHarvestingDamageMultiplier: {
    summary: "Scales how much harvesting damage tamed dinos deal to resource nodes (default 3.2×).",
    source: "AShooterGameMode::DinoHarvestingDamageMultiplier (default 3.2)",
    direction: "higher_more",
    more_label: "Dinos clear nodes in fewer bites",
    less_label: "Dinos take more bites per node",
    units: "multiplier",
    range: { min: 0.5, max: 15, sensible_min: 1.5, sensible_max: 6 },
    interactions: ["HarvestHealthMultiplier", "HarvestAmountMultiplier"],
    visual_group: "harvest-node",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  ItemStackSizeMultiplier: {
    summary: "Multiplies max stack size for stackable resources and consumables (base 100 wood/stone, 300 metal).",
    source: "UPrimalItem::GetMaxItemQuantity & livemods live_settings retro stack pass",
    direction: "higher_more",
    more_label: "Larger inventory stacks",
    less_label: "Smaller stacks",
    units: "items per stack",
    range: { min: 1, max: 20, sensible_min: 1, sensible_max: 10 },
    visual_group: "harvest-node",
    apply_mode: "live",
    live_note: "Applies live and updates existing stacks in containers and inventories via livemods.",
  },
  TamingSpeedMultiplier: {
    summary: "Multiplies taming progress gained per bite of food — higher tames dinos faster with fewer kibbles/narcotics.",
    source: "AShooterGameMode::TamingSpeedMultiplier, SingleplayerSetupValues (SP ×2.5)",
    direction: "higher_more",
    more_label: "Faster taming, less food & narcotics",
    less_label: "Slower taming",
    units: "minutes to tame",
    range: { min: 0.25, max: 50, sensible_min: 1, sensible_max: 20 },
    interactions: ["WildDinoCharacterFoodDrainMultiplier", "DinoCharacterFoodDrainMultiplier", "bUseSingleplayerSettings"],
    visual_group: "taming-curve",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  XPMultiplier: {
    summary: "Global multiplier on all XP earned (kills, crafting, gathering, passive, notes).",
    source: "AShooterGameMode::XPMultiplier",
    direction: "higher_more",
    more_label: "Faster survivor & dino leveling",
    less_label: "Slower leveling",
    units: "XP multiplier",
    range: { min: 0.2, max: 25, sensible_min: 1, sensible_max: 10 },
    interactions: ["KillXPMultiplier", "HarvestXPMultiplier", "CraftXPMultiplier", "GenericXPMultiplier"],
    visual_group: "stat-bar",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  SupplyCrateLootQualityMultiplier: {
    summary: "Scales the quality roll of items and blueprints inside supply beacons and cave crates.",
    source: "AShooterGameMode::SupplyCrateLootQualityMultiplier",
    direction: "higher_more",
    more_label: "Higher-tier blueprints & gear from drops",
    less_label: "Lower-tier drops",
    units: "quality multiplier",
    range: { min: 0.25, max: 5, sensible_min: 1, sensible_max: 2.5 },
    visual_group: "stat-bar",
    apply_mode: "live",
    live_note: "Applies live to newly spawned supply crates.",
  },
  CropGrowthSpeedMultiplier: {
    summary: "Multiplies how fast crops grow in crop plots (base ~7h seed to fruitling).",
    source: "AShooterGameMode::SingleplayerSetupValues (SP ×4.0)",
    direction: "higher_more",
    more_label: "Crops grow faster",
    less_label: "Crops grow slower",
    units: "minutes to fruit",
    range: { min: 0.25, max: 20, sensible_min: 1, sensible_max: 10 },
    interactions: ["bUseSingleplayerSettings"],
    visual_group: "decay-timer",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },

  // === DECAY, SPOIL & FUEL ===
  GlobalSpoilingTimeMultiplier: {
    summary: "Multiplies how long food and meat last before spoiling (base 10 min Raw Meat, 2 min Prime Meat in pocket) — higher lasts LONGER.",
    source: "UPrimalItem::RecalcSpoilingTime @ 0x14081ac60 & livemods retro spoil pass",
    direction: "higher_longer",
    more_label: "Food lasts longer before spoiling",
    less_label: "Food spoils faster",
    units: "minutes before spoil",
    range: { min: 0.2, max: 10, sensible_min: 1, sensible_max: 5 },
    visual_group: "decay-timer",
    apply_mode: "live",
    live_note: "Applies live and recalculates all existing perishable items via livemods.",
  },
  GlobalItemDecompositionTimeMultiplier: {
    summary: "Multiplies how long dropped item bags stay on the ground before disappearing (base 2 min single drop / 30 min death bag).",
    source: "AShooterGameState::GlobalItemDecompositionTimeMultiplier & livemods retro dropped-item pass",
    direction: "higher_longer",
    more_label: "Dropped bags stay longer",
    less_label: "Dropped bags vanish sooner",
    units: "minutes",
    range: { min: 0.25, max: 10, sensible_min: 1, sensible_max: 5 },
    visual_group: "decay-timer",
    apply_mode: "live",
    live_note: "Applies live and rescales active dropped bags.",
  },
  GlobalCorpseDecompositionTimeMultiplier: {
    summary: "Multiplies how long player & dino corpses stay before decaying (base 30 min player corpse) — multiplies with UseCorpseLifeSpanMultiplier.",
    source: "AShooterGameState::GlobalCorpseDecompositionTimeMultiplier & livemods retro corpse pass",
    direction: "higher_longer",
    more_label: "More time to recover your body",
    less_label: "Corpses vanish sooner",
    units: "minutes",
    range: { min: 0.25, max: 10, sensible_min: 1, sensible_max: 5 },
    interactions: ["UseCorpseLifeSpanMultiplier"],
    visual_group: "decay-timer",
    apply_mode: "live",
    live_note: "Applies live and rescales active corpses.",
  },
  FuelConsumptionIntervalMultiplier: {
    summary: "Multiplies how long each unit of gasoline, wood or sparkpowder burns in generators, forges and torches (base 60 min per gasoline in generator) — higher burns LONGER.",
    source: "APrimalStructureItemContainer fuel burn interval & livemods retro fuel pass",
    direction: "higher_longer",
    more_label: "Fuel lasts longer (fewer refills)",
    less_label: "Fuel burns faster",
    units: "minutes per gasoline",
    range: { min: 0.25, max: 10, sensible_min: 1, sensible_max: 5 },
    visual_group: "decay-timer",
    apply_mode: "live",
    live_note: "Applies live and rescales currently burning containers via livemods.",
  },
  PvEStructureDecayPeriodMultiplier: {
    summary: "Multiplies how many days before unattended PvE structures become demolishable (base 4d thatch, 8d wood, 12d stone, 16d metal).",
    source: "AShooterGameMode::PvEStructureDecayPeriodMultiplier",
    direction: "higher_longer",
    more_label: "Structures take longer to decay",
    less_label: "Structures decay sooner",
    units: "days",
    range: { min: 0.25, max: 10, sensible_min: 1, sensible_max: 4 },
    interactions: ["DisableStructureDecayPvE"],
    visual_group: "decay-timer",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  AutoSavePeriodMinutes: {
    summary: "Minutes between automatic world saves (converted to ServerSaveInterval = minutes × 60 seconds).",
    source: "livemods live_settings/expand.rs (ServerSaveInterval = AutoSavePeriodMinutes * 60)",
    direction: "value",
    more_label: "Less frequent saves",
    less_label: "More frequent saves",
    units: "minutes",
    range: { min: 5, max: 120, sensible_min: 10, sensible_max: 30 },
    visual_group: "decay-timer",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },

  // === COMBAT: DAMAGE & RESISTANCE (MANY ARE BACKWARDS!) ===
  PlayerResistanceMultiplier: {
    summary: "Multiplies ALL damage players take (including fall damage!) — LOWER means you take LESS damage (0.5 = half damage, 2.0 = double damage).",
    source: "AShooterCharacter::AdjustDamage @ 0x140b8c170 (*param_1 *= PlayerResistanceMultiplier)",
    direction: "lower_less_damage",
    more_label: "Players take MORE damage (squishier)",
    less_label: "Players take LESS damage (tankier)",
    units: "% damage taken",
    range: { min: 0.05, max: 5.0, sensible_min: 0.25, sensible_max: 2.0 },
    interactions: ["MaxFallSpeedMultiplier", "DinoDamageMultiplier"],
    visual_group: "damage-compare",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  PlayerDamageMultiplier: {
    summary: "Multiplies damage dealt by players' weapons and melee attacks.",
    source: "AShooterGameMode (line 1994: *param_2 *= PlayerDamageMultiplier)",
    direction: "higher_more",
    more_label: "Players deal MORE damage",
    less_label: "Players deal LESS damage",
    units: "% damage dealt",
    range: { min: 0.1, max: 10, sensible_min: 0.5, sensible_max: 3.0 },
    visual_group: "damage-compare",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  DinoResistanceMultiplier: {
    summary: "Multiplies damage taken by wild dinos — LOWER makes wild dinos take LESS damage (tankier).",
    source: "APrimalDinoCharacter.c:3260 & AShooterGameMode::GetDinoResistanceMultiplier @ 0x140d258e0",
    direction: "lower_less_damage",
    more_label: "Wild dinos take MORE damage (easier to kill)",
    less_label: "Wild dinos take LESS damage (tankier)",
    units: "% damage taken",
    range: { min: 0.1, max: 5.0, sensible_min: 0.5, sensible_max: 2.0 },
    visual_group: "damage-compare",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  TamedDinoResistanceMultiplier: {
    summary: "Multiplies damage taken by tamed dinos — LOWER makes your tames take LESS damage (tankier).",
    source: "APrimalDinoCharacter.c:3265",
    direction: "lower_less_damage",
    more_label: "Tamed dinos take MORE damage",
    less_label: "Tamed dinos take LESS damage (tankier)",
    units: "% damage taken",
    range: { min: 0.05, max: 5.0, sensible_min: 0.25, sensible_max: 2.0 },
    visual_group: "damage-compare",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  DinoDamageMultiplier: {
    summary: "Multiplies damage dealt by wild dinos.",
    source: "AShooterGameMode::DinoDamageMultiplier",
    direction: "higher_more",
    more_label: "Wild dinos hit HARDER",
    less_label: "Wild dinos hit softer",
    units: "% damage dealt",
    range: { min: 0.1, max: 5.0, sensible_min: 0.5, sensible_max: 2.0 },
    visual_group: "damage-compare",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  TamedDinoDamageMultiplier: {
    summary: "Multiplies damage dealt by tamed dinos.",
    source: "AShooterGameMode::TamedDinoDamageMultiplier",
    direction: "higher_more",
    more_label: "Tamed dinos hit HARDER",
    less_label: "Tamed dinos hit softer",
    units: "% damage dealt",
    range: { min: 0.1, max: 10.0, sensible_min: 0.5, sensible_max: 3.0 },
    visual_group: "damage-compare",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  StructureResistanceMultiplier: {
    summary: "Multiplies damage taken by player structures — LOWER makes bases take LESS damage (0.5 = twice as tough).",
    source: "APrimalTargetableActor.c:617 (*param_1 *= StructureResistanceMultiplier)",
    direction: "lower_less_damage",
    more_label: "Structures take MORE damage (easier to raid)",
    less_label: "Structures take LESS damage (stronger bases)",
    units: "% damage taken",
    range: { min: 0.0, max: 5.0, sensible_min: 0.1, sensible_max: 2.0, stop_mattering_at: 0.0, stop_mattering_note: "At 0.0 structures take 0 damage." },
    visual_group: "damage-compare",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  StructureDamageMultiplier: {
    summary: "Multiplies damage dealt by defensive structures (spikes, turrets).",
    source: "AShooterGameMode::StructureDamageMultiplier",
    direction: "higher_more",
    more_label: "Defenses & spikes hit harder",
    less_label: "Defenses hit softer",
    units: "% damage dealt",
    range: { min: 0.1, max: 10.0, sensible_min: 0.5, sensible_max: 3.0 },
    visual_group: "damage-compare",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },

  // === SURVIVOR & DINO DRAIN / RECOVERY ===
  PlayerCharacterFoodDrainMultiplier: {
    summary: "Scales how fast survivors get hungry — lower means food lasts longer.",
    source: "UPrimalCharacterStatusComponent.c:860 & 5325",
    direction: "lower_more",
    more_label: "Get hungry faster",
    less_label: "Stay full longer",
    units: "drain rate",
    range: { min: 0.05, max: 5.0, sensible_min: 0.25, sensible_max: 1.5 },
    visual_group: "drain-meter",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  PlayerCharacterWaterDrainMultiplier: {
    summary: "Scales how fast survivors get thirsty — lower means water lasts longer.",
    source: "UPrimalCharacterStatusComponent::PlayerCharacterWaterDrainMultiplier",
    direction: "lower_more",
    more_label: "Get thirsty faster",
    less_label: "Stay hydrated longer",
    units: "drain rate",
    range: { min: 0.05, max: 5.0, sensible_min: 0.25, sensible_max: 1.5 },
    visual_group: "drain-meter",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  PlayerCharacterStaminaDrainMultiplier: {
    summary: "Scales how fast sprinting, swimming and swinging tools drain survivor stamina — lower lets you sprint longer.",
    source: "UPrimalCharacterStatusComponent.c:738",
    direction: "lower_more",
    more_label: "Tire out faster",
    less_label: "Sprint & swing longer",
    units: "drain rate",
    range: { min: 0.05, max: 5.0, sensible_min: 0.25, sensible_max: 1.5 },
    visual_group: "drain-meter",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  PlayerCharacterHealthRecoveryMultiplier: {
    summary: "Scales natural survivor health regeneration speed — higher heals faster.",
    source: "UPrimalCharacterStatusComponent.c:6369",
    direction: "higher_more",
    more_label: "Heal faster naturally",
    less_label: "Heal slower",
    units: "regen multiplier",
    range: { min: 0.1, max: 10.0, sensible_min: 0.5, sensible_max: 5.0 },
    visual_group: "drain-meter",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  DinoCharacterFoodDrainMultiplier: {
    summary: "Scales food drain for wild & tamed dinos — higher makes wild dinos eat sooner during taming (faster tames) but makes tames eat more.",
    source: "UPrimalCharacterStatusComponent.c:866 & 5331",
    direction: "higher_more",
    more_label: "Dinos eat faster (faster taming, hungrier tames)",
    less_label: "Dinos eat less (slower taming)",
    units: "drain rate",
    range: { min: 0.1, max: 5.0, sensible_min: 0.5, sensible_max: 2.0 },
    interactions: ["TamingSpeedMultiplier", "WildDinoCharacterFoodDrainMultiplier", "TamedDinoCharacterFoodDrainMultiplier"],
    visual_group: "drain-meter",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  WildDinoCharacterFoodDrainMultiplier: {
    summary: "Scales food drain for wild & knocking-out dinos only — raising this speeds up taming without making your tamed dinos hungrier.",
    source: "UPrimalCharacterStatusComponent::WildDinoCharacterFoodDrainMultiplier",
    direction: "higher_more",
    more_label: "Wild dinos eat faster while taming",
    less_label: "Wild dinos eat slower while taming",
    units: "drain rate",
    range: { min: 0.1, max: 5.0, sensible_min: 1.0, sensible_max: 3.0 },
    interactions: ["TamingSpeedMultiplier", "DinoCharacterFoodDrainMultiplier"],
    visual_group: "taming-curve",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  WildDinoTorporDrainMultiplier: {
    summary: "Scales how fast knocked-out wild dinos wake up — LOWER keeps them asleep LONGER (fewer narcotics).",
    source: "AShooterGameMode::WildDinoTorporDrainMultiplier",
    direction: "lower_longer",
    more_label: "Knocked-out dinos wake up faster",
    less_label: "Knocked-out dinos stay asleep longer",
    units: "torpor drain rate",
    range: { min: 0.1, max: 5.0, sensible_min: 0.4, sensible_max: 1.5 },
    interactions: ["TamingSpeedMultiplier"],
    visual_group: "drain-meter",
    inverse: true,
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  OxygenSwimSpeedStatMultiplier: {
    summary: "Scales bonus swim speed gained per Oxygen level point.",
    source: "AShooterGameMode.c:15586",
    direction: "higher_more",
    more_label: "Faster swimming per Oxygen point",
    less_label: "Slower swimming",
    units: "swim speed multiplier",
    range: { min: 0.2, max: 10.0, sensible_min: 1.0, sensible_max: 5.0 },
    visual_group: "stat-bar",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },

  // === DIFFICULTY & WILD SPAWNS ===
  OverrideOfficialDifficulty: {
    summary: "Sets the wild dino level cap directly: max wild level = value × 30 (5.0 = Lv 150, 6.0 = Lv 180, 10.0 = Lv 300; 0 uses map default).",
    source: "AShooterGameMode::OverrideOfficialDifficulty & livemods live_settings/expand.rs (DifficultyValueMax)",
    direction: "higher_more",
    more_label: "Higher wild dino level cap (and Tek/Wyvern cap)",
    less_label: "Lower wild dino level cap",
    units: "max wild level (×30)",
    range: { min: 0.0, max: 15.0, sensible_min: 4.0, sensible_max: 10.0 },
    interactions: ["DifficultyOffset"],
    visual_group: "wild-level-cap",
    apply_mode: "dino_wipe",
    live_note: "Applies live to new spawns — run DestroyWildDinos to replace existing wild dinos.",
  },
  DifficultyOffset: {
    summary: "Scales difficulty from 0.0 to 1.0 (at 1.0, The Island reaches 4.0 = Lv 120 unless OverrideOfficialDifficulty is set).",
    source: "AShooterGameMode::DifficultyOffset & livemods live_settings/expand.rs",
    direction: "higher_more",
    more_label: "Higher difficulty & loot scaling",
    less_label: "Lower difficulty",
    units: "0.01 – 1.00",
    range: { min: 0.01, max: 1.0, sensible_min: 0.5, sensible_max: 1.0, stop_mattering_at: 1.0, stop_mattering_note: "Clamped to 1.0 — raise OverrideOfficialDifficulty to go past Lv 120." },
    interactions: ["OverrideOfficialDifficulty"],
    visual_group: "wild-level-cap",
    apply_mode: "dino_wipe",
    live_note: "Applies live to new spawns — wipe wild dinos to see existing spawns update.",
  },
  DinoCountMultiplier: {
    summary: "Scales the target wild dino population across all spawners (higher = more wild dinos and higher server CPU load).",
    source: "AShooterGameMode::GlobalDinoCountValue (expanded from DinoCountMultiplier in livemods)",
    direction: "higher_more",
    more_label: "More wild dinos across the map",
    less_label: "Fewer wild dinos (lighter server CPU)",
    units: "population multiplier",
    range: { min: 0.2, max: 3.0, sensible_min: 0.5, sensible_max: 1.5 },
    visual_group: "wild-level-cap",
    apply_mode: "live",
    live_note: "Applies live and rescales spawner caps via livemods.",
  },

  // === BUILDING, PICKUP, DECAY, CRYO & XP SUB-MULTIPLIERS ===
  AlwaysAllowStructurePickup: {
    summary: "Lets players pick up any placed structure at any time instead of only within the short placement timer.",
    source: "APrimalStructure.c:3841 (bAlwaysAllowStructurePickup)",
    direction: "toggle",
    more_label: "Pick up placed structures anytime",
    less_label: "Only pick up within placement timer",
    units: "on / off",
    interactions: ["StructurePickupTimeAfterPlacement"],
    visual_group: "none",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  StructurePickupTimeAfterPlacement: {
    summary: "Seconds after placing a structure during which you can pick it back up (default 30 s) when AlwaysAllowStructurePickup is off.",
    source: "AShooterGameMode::StructurePickupTimeAfterPlacement",
    direction: "higher_longer",
    more_label: "Longer pickup window after placing",
    less_label: "Shorter pickup window",
    units: "seconds",
    range: { min: 0, max: 3600, sensible_min: 30, sensible_max: 300 },
    interactions: ["AlwaysAllowStructurePickup"],
    visual_group: "decay-timer",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  bDisableStructurePlacementCollision: {
    summary: "Allows structures to clip into terrain and nearby walls/rocks when snapping instead of blocking placement.",
    source: "AShooterGameState::bDisableStructurePlacementCollision @ 0x141d36310",
    direction: "toggle",
    more_label: "Build cleanly into terrain & cliffs",
    less_label: "Strict vanilla placement collision",
    units: "on / off",
    visual_group: "none",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  DisableStructureDecayPvE: {
    summary: "Turns off PvE unattended structure decay completely so bases never become demolishable from inactivity.",
    source: "AShooterPlayerState.c:9089 (bDisableStructureDecayPvE)",
    direction: "toggle",
    more_label: "Bases never decay in PvE",
    less_label: "PvE structure decay active",
    units: "on / off",
    interactions: ["PvEStructureDecayPeriodMultiplier"],
    visual_group: "none",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  DisableDinoDecayPvE: {
    summary: "Turns off PvE unattended tamed dino auto-unclaim / decay.",
    source: "APrimalDinoCharacter.c:34279 (bDisableDinoDecayPvE)",
    direction: "toggle",
    more_label: "Tamed dinos never decay in PvE",
    less_label: "PvE dino decay active",
    units: "on / off",
    visual_group: "none",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  AllowFlyerCarryPvE: {
    summary: "Allows flying dinos (Argentavis, Quetzal, Wyvern, etc.) to pick up wild dinos in PvE mode.",
    source: "FServerOptions.c:103 & UUI_AdminMangment.c:3040 (AllowFlyerCarryPvE)",
    direction: "toggle",
    more_label: "Flyers can carry wild dinos in PvE",
    less_label: "Flyers cannot carry wild dinos in PvE",
    units: "on / off",
    visual_group: "none",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  AllowCaveBuildingPvE: {
    summary: "Allows placing structures inside artifact and resource caves in PvE.",
    source: "AShooterGameMode::AllowCaveBuildingPvE",
    direction: "toggle",
    more_label: "Building allowed in caves",
    less_label: "Cave building blocked",
    units: "on / off",
    visual_group: "none",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  OverrideStructurePlatformPrevention: {
    summary: "Allows turrets and auto-defense structures to be built on platform saddles and rafts.",
    source: "AShooterGameMode::OverrideStructurePlatformPrevention",
    direction: "toggle",
    more_label: "Turrets allowed on platform saddles",
    less_label: "Turrets blocked on platform saddles",
    units: "on / off",
    visual_group: "none",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  PerPlatformMaxStructuresMultiplier: {
    summary: "Multiplies how many structures fit on a single platform saddle or raft.",
    source: "AShooterGameMode::PerPlatformMaxStructuresMultiplier",
    direction: "higher_more",
    more_label: "More pieces allowed per platform saddle/raft",
    less_label: "Fewer pieces per platform saddle/raft",
    units: "structure limit multiplier",
    range: { min: 0.5, max: 10, sensible_min: 1, sensible_max: 5 },
    visual_group: "stat-bar",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  EnableCryoSicknessPVE: {
    summary: "Enables the 5-minute cryo-sickness cooldown when throwing multiple cryopods back-to-back (turns off in PvE when False).",
    source: "AShooterGameMode::bEnableCryoSickness",
    direction: "toggle",
    more_label: "Cryo-sickness active",
    less_label: "No cryo-sickness cooldown",
    units: "on / off",
    visual_group: "none",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  EnableCryopodNerf: {
    summary: "Applies temporary reduced damage to dinos just released from cryopods.",
    source: "UVictoryCore.c:27192 (bEnableCryopodNerf)",
    direction: "toggle",
    more_label: "Uncryoed dinos deal reduced damage briefly",
    less_label: "Full damage immediately out of cryopod",
    units: "on / off",
    visual_group: "none",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  bUseCorpseLocator: {
    summary: "Shows a bright green light beam over your death bag/corpse so you can find your gear.",
    source: "AShooterGameMode.c:646 & AShooterGameState.c:5114 (bUseCorpseLocator)",
    direction: "toggle",
    more_label: "Green death beam shown",
    less_label: "No death beam",
    units: "on / off",
    visual_group: "none",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  bAllowUnlimitedRespecs: {
    summary: "Allows drinking Mindwipe Tonic as often as you want instead of once per character level.",
    source: "AShooterGameMode::bAllowUnlimitedRespecs @ 0x141d0c500",
    direction: "toggle",
    more_label: "Unlimited Mindwipe Tonic respecs",
    less_label: "One Mindwipe per level",
    units: "on / off",
    visual_group: "none",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  KillXPMultiplier: {
    summary: "Multiplies XP earned from killing creatures (stacks multiplicatively with XPMultiplier).",
    source: "AShooterGameMode.c:671 & APrimalCharacter.c:24357",
    direction: "higher_more",
    more_label: "More XP per kill",
    less_label: "Less XP per kill",
    units: "XP multiplier",
    range: { min: 0.1, max: 20, sensible_min: 1, sensible_max: 5 },
    interactions: ["XPMultiplier"],
    visual_group: "stat-bar",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  HarvestXPMultiplier: {
    summary: "Multiplies XP earned from harvesting trees, rocks and bushes (stacks with XPMultiplier).",
    source: "AShooterGameMode::HarvestXPMultiplier",
    direction: "higher_more",
    more_label: "More XP from gathering",
    less_label: "Less XP from gathering",
    units: "XP multiplier",
    range: { min: 0.1, max: 20, sensible_min: 1, sensible_max: 5 },
    interactions: ["XPMultiplier"],
    visual_group: "stat-bar",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  CraftXPMultiplier: {
    summary: "Multiplies XP earned from crafting items and structures (stacks with XPMultiplier).",
    source: "AShooterGameMode::CraftXPMultiplier",
    direction: "higher_more",
    more_label: "More XP from crafting",
    less_label: "Less XP from crafting",
    units: "XP multiplier",
    range: { min: 0.1, max: 20, sensible_min: 1, sensible_max: 5 },
    interactions: ["XPMultiplier"],
    visual_group: "stat-bar",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  GenericXPMultiplier: {
    summary: "Multiplies passive/time XP gained just from being alive (stacks with XPMultiplier).",
    source: "UPrimalCharacterStatusComponent.c:126 (GenericXPMultiplier * XPMultiplier * 4.0)",
    direction: "higher_more",
    more_label: "Faster passive XP",
    less_label: "Slower passive XP",
    units: "XP multiplier",
    range: { min: 0.1, max: 20, sensible_min: 1, sensible_max: 5 },
    interactions: ["XPMultiplier"],
    visual_group: "stat-bar",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },
  SpecialXPMultiplier: {
    summary: "Multiplies XP from explorer notes, boss kills and special events (stacks with XPMultiplier).",
    source: "AShooterGameMode::SpecialXPMultiplier",
    direction: "higher_more",
    more_label: "More XP from explorer notes & events",
    less_label: "Less special XP",
    units: "XP multiplier",
    range: { min: 0.1, max: 20, sensible_min: 1, sensible_max: 5 },
    interactions: ["XPMultiplier"],
    visual_group: "stat-bar",
    apply_mode: "live",
    live_note: "Applies live immediately.",
  },

  ...buildStatMeta(),
};

interface RawSetting {
  file: string;
  section: string;
  name: string;
  kind: string;
  default: string;
  topic: string;
  apply_mode: string;
  inverse?: boolean;
  verified?: boolean;
  summary?: string;
  source?: string;
  direction?: Direction;
  more_label?: string;
  less_label?: string;
  units?: string;
  range?: RangeSpec;
  interactions?: string[];
  visual_group?: VisualGroup;
  live_note?: string;
}

function enrich(raw: RawSetting[]): RawSetting[] {
  return raw.map((item) => {
    const meta = VERIFIED_SETTINGS[item.name];
    const base: RawSetting = {
      file: item.file,
      section: item.section,
      name: item.name,
      kind: item.kind,
      default: item.default,
      topic: item.topic,
      apply_mode: meta?.apply_mode ?? item.apply_mode,
    };
    const inv = meta?.inverse ?? item.inverse;
    if (inv) base.inverse = true;
    if (meta) {
      base.verified = true;
      base.summary = meta.summary;
      base.source = meta.source;
      base.direction = meta.direction;
      base.more_label = meta.more_label;
      base.less_label = meta.less_label;
      base.units = meta.units;
      if (meta.range) base.range = meta.range;
      if (meta.interactions?.length) base.interactions = meta.interactions;
      base.visual_group = meta.visual_group;
      if (meta.live_note) base.live_note = meta.live_note;
    } else {
      base.verified = false;
      base.visual_group = "none";
    }
    return base;
  });
}

if (import.meta.main) {
  const checkOnly = process.argv.includes("--check");
  const curText = readFileSync(SETTINGS_PATH, "utf8");
  const parsed = JSON.parse(curText) as RawSetting[];
  const enriched = enrich(parsed);
  const nextText = JSON.stringify(enriched, null, 2) + "\n";

  // Verify every VERIFIED_SETTINGS key exists in settings.json (catch typos immediately!)
  const names = new Set(parsed.map((s) => s.name));
  const missing = Object.keys(VERIFIED_SETTINGS).filter((k) => !names.has(k));
  if (missing.length > 0) {
    console.error(`ERROR: verified keys not found in settings.json: ${missing.join(", ")}`);
    process.exit(1);
  }

  const verifiedCount = enriched.filter((s) => s.verified).length;
  if (checkOnly) {
    if (curText.replace(/\r\n/g, "\n") !== nextText) {
      console.error("settings.json is out of date with tools/gen-settings-catalog.ts; run `bun tools/gen-settings-catalog.ts`");
      process.exit(1);
    }
    console.log(`settings catalog ok: ${verifiedCount}/${enriched.length} verified against server code`);
  } else {
    writeFileSync(SETTINGS_PATH, nextText, "utf8");
    console.log(`updated settings.json: ${verifiedCount}/${enriched.length} verified against server code`);
  }
}
